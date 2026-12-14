//! `run.start`, `run.get`, `run.list`, `run.answer`, `run.stop`, `step.result`, `step.skip`
//! and `step.retry` with the core off (`src/api/ops-workflow.ts`). Run grants and participant
//! reads use the same stored principal and target checks as the grant module.
use crate::params::{self, Shape};
use crate::{deps, service};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, NativeOp, OpFuture},
};
use serde_json::{Map, Value};

pub const RUN_OPS: [&str; 20] = [
    "run.set_priority",
    "run.set_planner",
    "run.set_auto",
    "run.seen",
    "run.decide",
    "run.pause",
    "run.resume",
    "run.set_budget",
    "run.sync_base",
    "run.start",
    "run.get",
    "run.list",
    "run.answer",
    "run.stop",
    "run.retry_orchestrator",
    "step.result",
    "step.skip",
    "step.retry",
    "run.choose",
    "run.submit_graph",
];

/// The refusal an executor or orchestrator session gets for workflow management.
pub const WORKFLOW_OPS_REFUSAL: &str = "PACER_ROLE=executor: workflow and run operations are for the person and the planner; report your result with step.result.";

/// With the TypeScript core running, it owns every run (one engine writes a run); with the
/// core off these operations are native.
pub fn run_ops_stay_forwarded(op: &str) -> bool {
    RUN_OPS.contains(&op) && !pacer_foundation::core_off::is_off()
}

fn set(ctx: &Ctx, name: &str) -> bool {
    ctx.env.get(name).is_some_and(|v| !v.is_empty())
}

fn refuse(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::NotAllowed, message.into())
}

fn role(ctx: &Ctx, name: &str) -> bool {
    ctx.env.get("PACER_ROLE").is_some_and(|r| r == name)
}

/// `isExecutorSession`: the executor role, or a working directory inside a task worktree.
fn executor_session(ctx: &Ctx) -> bool {
    if role(ctx, "executor") {
        return true;
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    pacer_lifecycle::files_search::executor_session(ctx, &cwd, || {
        pacer_config::strategy::load_strategy(&ctx.pacer_home)
            .ok()
            .and_then(|s| {
                s.get("providers")?
                    .as_object()
                    .map(|m| m.keys().cloned().collect())
            })
            .unwrap_or_default()
    })
}

/// `assertPersonCaller`.
fn person(ctx: &Ctx) -> Result<(), CoreError> {
    if set(ctx, "PACER_RUN_GRANT") {
        return Err(refuse(
            "A run grant cannot call person-only workflow operations",
        ));
    }
    if role(ctx, "orchestrator") || executor_session(ctx) {
        return Err(refuse(WORKFLOW_OPS_REFUSAL));
    }
    Ok(())
}

/// `assertRunReader`: the person, a live run grant, or a verified run participant.
fn reader(ctx: &Ctx) -> Result<(), CoreError> {
    if set(ctx, "PACER_RUN_GRANT") {
        crate::grant::authorize(ctx, "run.list", &Value::Null)?;
        return Ok(());
    }
    if set(ctx, "PACER_TASK_ID") {
        let db = crate::db::open(ctx)?;
        if crate::participant::caller(ctx, &db)?.is_some() {
            return Ok(());
        }
    }
    person(ctx)?;
    if set(ctx, "PACER_WORK_GRANT") || set(ctx, "PACER_ENFORCEMENT_TOKEN") {
        return Err(refuse(WORKFLOW_OPS_REFUSAL));
    }
    Ok(())
}

/// `requireStepWorker`: the calling executor's own step task, proven by its credential
/// when it has one.
fn step_worker(ctx: &Ctx) -> Result<String, CoreError> {
    if set(ctx, "PACER_RUN_GRANT") {
        let grant = crate::grant::authorize(ctx, "step.result", &Value::Null)?;
        return crate::grant::task_id(&crate::db::open(ctx)?, &grant)?
            .ok_or_else(|| refuse("Operation is outside this run grant"));
    }
    if role(ctx, "orchestrator") {
        return Err(refuse("A run grant is required"));
    }
    let id = ctx
        .env
        .get("PACER_TASK_ID")
        .filter(|v| !v.is_empty())
        .cloned();
    let credential = set(ctx, "PACER_WORK_GRANT") || set(ctx, "PACER_ENFORCEMENT_TOKEN");
    if credential {
        let wrong = || refuse("This credential does not belong to the calling workflow step");
        let Some(id) = id.filter(|_| !set(ctx, "PACER_ASSISTANT_GRANT") && executor_session(ctx))
        else {
            return Err(wrong());
        };
        let mut store = pacer_store::TaskStore::open(&ctx.pacer_home)
            .map_err(pacer_workflow::defs::internal)?;
        let db = store.connection().map_err(pacer_workflow::defs::internal)?;
        if let Some(token) = ctx
            .env
            .get("PACER_ENFORCEMENT_TOKEN")
            .filter(|v| !v.is_empty())
        {
            match pacer_lifecycle::work_grants::authorize_enforcement_token(db, token, ctx.now) {
                Ok((task, _)) if task == id => {}
                _ => return Err(wrong()),
            }
        }
        if let Some(token) = ctx.env.get("PACER_WORK_GRANT").filter(|v| !v.is_empty()) {
            match pacer_lifecycle::work_grants::authorize_work_grant(db, token, ctx.now) {
                Ok(node) if node["taskId"].as_str() == Some(id.as_str()) => {}
                _ => return Err(wrong()),
            }
        }
        return Ok(id);
    }
    match id {
        Some(id) if executor_session(ctx) => {
            if reports_with_credential(ctx, &id) {
                return Err(refuse(
                    "This workflow step reports with its attempt credential",
                ));
            }
            Ok(id)
        }
        _ => Err(refuse("pacer ask works only inside a delegated task")),
    }
}

/// `reportsWithCredential`: a step task whose work policy issues its attempts a credential.
fn reports_with_credential(ctx: &Ctx, id: &str) -> bool {
    let Ok(mut state) = pacer_lifecycle::AdmissionState::open(&ctx.pacer_home) else {
        return false;
    };
    state.work(id).ok().flatten().is_some_and(|node| {
        node["options"]["delegationEnforcement"] == "strict"
            || node["options"]["allowDelegation"] == true
    })
}

async fn blocking<T: Send + 'static>(
    ctx: &Ctx,
    body: impl FnOnce(Ctx) -> Result<T, CoreError> + Send + 'static,
) -> Result<T, CoreError> {
    let ctx = ctx.clone();
    tokio::task::spawn_blocking(move || body(ctx))
        .await
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?
}

fn checked(shape: Shape, params: &Value) -> Result<Map<String, Value>, CoreError> {
    params::check(shape, params)
}

fn owned(p: &Map<String, Value>, name: &str) -> String {
    params::text(p, name).unwrap_or_default().to_owned()
}

/// A relative `repo` that names a directory from `cwd` becomes that directory's absolute path
/// before the run is written. The TypeScript core resolved it against its one process; here
/// the door that starts a run and the service that delegates its later steps are different
/// processes, so the run must not keep a path whose meaning depends on the reader's cwd. A
/// value that is no such directory (a project key) is kept as given.
pub fn absolute_repo(repo: &str, cwd: &std::path::Path) -> String {
    let path = std::path::Path::new(repo);
    if path.is_absolute() {
        return repo.to_owned();
    }
    let joined = cwd.join(path);
    if !joined.is_dir() {
        return repo.to_owned();
    }
    std::fs::canonicalize(&joined)
        .unwrap_or(joined)
        .to_string_lossy()
        .into_owned()
}

/// `run.start`'s repository. The stdio door runs in the caller's directory, so a relative
/// path resolves there ([`absolute_repo`]). The service answers HTTP callers whose directory
/// it does not know: a relative path (`.`-prefixed, or a directory from the service's own
/// directory) is refused instead of silently naming a directory the caller did not mean.
pub fn start_repo(repo: &str, cwd: &std::path::Path, service: bool) -> Result<String, CoreError> {
    let relative = !std::path::Path::new(repo).is_absolute()
        && (repo.starts_with('.') || cwd.join(repo).is_dir());
    if service && relative {
        return Err(CoreError::new(
            Code::InvalidInput,
            format!(
                "repo '{repo}' is a relative path; give the repository's absolute path (the service does not know the caller's directory)"
            ),
        ));
    }
    Ok(absolute_repo(repo, cwd))
}

fn start(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = checked(params::START, &params)?;
        person(ctx)?;
        let cwd = std::env::current_dir().unwrap_or_default();
        let repo = start_repo(&owned(&p, "repo"), &cwd, deps::is_service_process())?;
        let input = service::StartInput {
            workflow: owned(&p, "workflow"),
            repo,
            brief: owned(&p, "brief"),
            title: params::text(&p, "title").map(str::to_owned),
            priority: params::text(&p, "priority").map(str::to_owned),
            publish: params::text(&p, "publish").map(str::to_owned),
            origin: Some("human".into()),
        };
        blocking(ctx, move |ctx| {
            let tasks = deps::step_tasks()?;
            let host = deps::plugin_host(&ctx);
            service::start_run(&ctx, tasks.as_ref(), &host, &input)
        })
        .await
    })
}

fn get(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = checked(params::GET, &params)?;
        reader(ctx)?;
        let id = owned(&p, "id");
        blocking(ctx, move |ctx| service::get(&ctx, &id, true)).await
    })
}

fn list(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = checked(params::LIST, &params)?;
        reader(ctx)?;
        let status = params::text(&p, "status").map(str::to_owned);
        blocking(ctx, move |ctx| service::list(&ctx, status.as_deref())).await
    })
}

fn answer(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = checked(params::ANSWER, &params)?;
        person(ctx)?;
        let (id, step, given) = (owned(&p, "id"), owned(&p, "step"), owned(&p, "answer"));
        let note = params::text(&p, "note").map(str::to_owned);
        let rev = params::int(&p, "expect_rev").unwrap_or(0);
        blocking(ctx, move |ctx| {
            let tasks = deps::step_tasks()?;
            service::answer(
                &ctx,
                tasks.as_ref(),
                &id,
                &step,
                &given,
                note.as_deref(),
                rev,
            )
        })
        .await
    })
}

fn stop(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = checked(params::STOP, &params)?;
        person(ctx)?;
        let id = owned(&p, "id");
        let rev = params::int(&p, "expect_rev").unwrap_or(0);
        blocking(ctx, move |ctx| {
            let tasks = deps::step_tasks()?;
            service::stop(&ctx, tasks.as_ref(), &id, rev)
        })
        .await
    })
}

fn result(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = checked(params::RESULT, &params)?;
        let value = p.get("result").cloned().unwrap_or(Value::Null);
        blocking(ctx, move |ctx| {
            let task = step_worker(&ctx)?;
            service::step_result(&ctx, &task, &value)
        })
        .await
    })
}

fn skip_or_retry(ctx: &Ctx, params: Value, retry: bool) -> OpFuture<'_> {
    Box::pin(async move {
        let kind = if retry { "retry" } else { "skip" };
        let p = checked(params::SKIP_RETRY, &params)?;
        if set(ctx, "PACER_RUN_GRANT") {
            crate::grant::authorize(ctx, &format!("step.{kind}"), &params)?;
        } else {
            person(ctx)?;
        }
        if set(ctx, "PACER_WORK_GRANT")
            || set(ctx, "PACER_ENFORCEMENT_TOKEN")
            || set(ctx, "PACER_ASSISTANT_GRANT")
        {
            return Err(refuse(format!(
                "step.{kind} is for the person and the run's planner"
            )));
        }
        let Some(rev) = params::int(&p, "expect_rev") else {
            return Err(CoreError::new(Code::InvalidInput, "expect_rev is required"));
        };
        let (id, step) = (owned(&p, "id"), owned(&p, "step"));
        let branch = params::text(&p, "branch").map(str::to_owned);
        blocking(ctx, move |ctx| {
            let tasks = deps::step_tasks()?;
            service::skip_or_retry(
                &ctx,
                tasks.as_ref(),
                &id,
                &step,
                branch.as_deref(),
                rev,
                retry,
            )
        })
        .await
    })
}

/// `run.choose`: only a live run grant whose root run is this run's root.
fn choose(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = checked(params::CHOOSE, &params)?;
        let (id, step) = (owned(&p, "id"), owned(&p, "step"));
        let (workflow, reason) = (owned(&p, "workflow"), owned(&p, "reason"));
        blocking(ctx, move |ctx| {
            let refused = || refuse("run.choose requires a live run grant for this run");
            let bearer = ctx.env.get("PACER_RUN_GRANT").cloned().unwrap_or_default();
            let db = crate::db::open(&ctx)?;
            let Some(granted) = crate::choose::verify_run_grant(&db, &bearer, ctx.now) else {
                return Err(refused());
            };
            if crate::db::root_run_id(&db, &id)? != granted {
                return Err(refused());
            }
            drop(db);
            let tasks = deps::step_tasks()?;
            let host = deps::plugin_host(&ctx);
            service::choose(&ctx, tasks.as_ref(), &host, &id, &step, &workflow, &reason)
        })
        .await
    })
}

fn submit_graph(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = checked(
            &[
                ("id", params::Field::RunId, true),
                ("step", params::Field::Str(1, 128), true),
                ("source", params::Field::Source, true),
            ],
            &params,
        )?;
        crate::grant::authorize(ctx, "run.submit_graph", &params)?;
        let source = p.get("source").cloned().unwrap_or(Value::Null);
        let (id, step) = (owned(&p, "id"), owned(&p, "step"));
        blocking(ctx, move |ctx| {
            crate::generate::submit_and_start(
                &ctx,
                deps::step_tasks()?.as_ref(),
                &id,
                &step,
                &source,
            )
        })
        .await
    })
}
fn decide(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let summary = params["kind"] == "summary";
        let shape: Shape = if summary {
            params::SUMMARY
        } else {
            &[
                ("id", params::Field::RunId, true),
                ("step", params::Field::Str(1, 128), true),
                ("choice", params::Field::Str(1, 4000), true),
                ("reason", params::Field::Str(1, 4000), true),
                ("kind", params::Field::Enum(&["decide"]), false),
            ]
        };
        let p = checked(shape, &params)?;
        if summary && owned(&p, "summary").len() > crate::summary::MAX_BYTES {
            return Err(CoreError::new(
                Code::InvalidInput,
                "summary: Summary exceeds 4096 bytes UTF-8",
            ));
        }
        crate::grant::authorize(ctx, "run.decide", &params)?;
        blocking(ctx, move |ctx| {
            let tasks = deps::step_tasks()?;
            let id = owned(&p, "id");
            if summary {
                crate::decide::summary(
                    &ctx,
                    tasks.as_ref(),
                    &id,
                    &owned(&p, "summary"),
                    params::text(&p, "reason"),
                )
            } else {
                crate::decide::step(
                    &ctx,
                    tasks.as_ref(),
                    &id,
                    &owned(&p, "step"),
                    &owned(&p, "choice"),
                    &owned(&p, "reason"),
                )
            }
        })
        .await
    })
}

fn skip(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    skip_or_retry(ctx, params, false)
}

fn retry(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    skip_or_retry(ctx, params, true)
}

fn sync_base(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = checked(params::STOP, &params)?;
        if set(ctx, "PACER_RUN_GRANT") {
            crate::grant::authorize(ctx, "run.sync_base", &params)?;
        } else {
            person(ctx)?;
        }
        let id = owned(&p, "id");
        let rev = params::int(&p, "expect_rev").unwrap_or(0);
        blocking(ctx, move |ctx| crate::branch::sync_base(&ctx, &id, rev)).await
    })
}
fn retry_orchestrator(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = checked(params::STOP, &params)?;
        person(ctx)?;
        if set(ctx, "PACER_WORK_GRANT")
            || set(ctx, "PACER_ENFORCEMENT_TOKEN")
            || set(ctx, "PACER_ASSISTANT_GRANT")
        {
            return Err(refuse(WORKFLOW_OPS_REFUSAL));
        }
        let id = owned(&p, "id");
        let rev = params::int(&p, "expect_rev").unwrap_or(0);
        blocking(ctx, move |ctx| {
            let mut conn = crate::db::open(&ctx)?;
            Ok(crate::turns::retry(&mut conn, &id, rev, ctx.now)?.entity_value())
        })
        .await
    })
}

fn set_budget(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = checked(params::SET_BUDGET, &params)?;
        if !p.contains_key("orchestrator_turns") && !p.contains_key("message_turns") {
            return Err(CoreError::new(
                Code::InvalidInput,
                "params: orchestrator_turns or message_turns is required",
            ));
        }
        person(ctx)?;
        let id = owned(&p, "id");
        let rev = params::int(&p, "expect_rev").unwrap_or(0);
        let planning = params::int(&p, "orchestrator_turns");
        let messages = params::int(&p, "message_turns");
        blocking(ctx, move |ctx| {
            let mut conn = crate::db::open(&ctx)?;
            Ok(
                crate::budget::set(&mut conn, &id, rev, planning, messages, ctx.now)?
                    .entity_value(),
            )
        })
        .await
    })
}

fn published_entity(ctx: &Ctx, run: &crate::model::RunRow) -> Value {
    let value = run.entity_value();
    let _ = pacer_store::publish(
        ctx,
        &[serde_json::json!({"type":"entity","data":{"kind":"run","id":run.id,"value":value}})],
    );
    value
}

fn pause_or_resume(ctx: &Ctx, params: Value, pause: bool) -> OpFuture<'_> {
    Box::pin(async move {
        let p = checked(params::STOP, &params)?;
        person(ctx)?;
        let id = owned(&p, "id");
        let rev = params::int(&p, "expect_rev").unwrap_or(0);
        blocking(ctx, move |ctx| {
            let mode = crate::pacing::mode(&ctx);
            let mut conn = crate::db::open(&ctx)?;
            crate::pacing::person(&mut conn, &id, rev, pause, &mode, ctx.now)?;
            if !pause {
                let mut queue = std::collections::VecDeque::from([id.clone()]);
                let mut visited = std::collections::HashSet::new();
                while let Some(owner) = queue.pop_front() {
                    if !visited.insert(owner.clone()) {
                        continue;
                    }
                    let run = crate::db::require_run(&conn, &owner)?;
                    if !run.is_terminal()
                        && run.paused().is_none()
                        && crate::db::steps_of_run(&conn, &owner)?.is_empty()
                    {
                        let tasks = deps::step_tasks()?;
                        let fx = service::start_missing_entry(&ctx, &mut conn, &run)?;
                        crate::engine::apply(&ctx, &mut conn, tasks.as_ref(), fx);
                    }
                    queue.extend(
                        crate::db::live_runs(&conn)?
                            .into_iter()
                            .filter(|r| r.parent_run_id.as_deref() == Some(&owner))
                            .map(|r| r.id),
                    );
                }
            }
            Ok(published_entity(&ctx, &crate::db::require_run(&conn, &id)?))
        })
        .await
    })
}
fn pause(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    pause_or_resume(ctx, params, true)
}
fn resume(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    pause_or_resume(ctx, params, false)
}

fn setting<'a>(ctx: &'a Ctx, params: Value, which: &'static str) -> OpFuture<'a> {
    Box::pin(async move {
        let shape = match which {
            "priority" => params::SET_PRIORITY,
            "planner" => params::SET_PLANNER,
            _ => params::SET_AUTO,
        };
        let p = checked(shape, &params)?;
        if which == "auto" && !p.contains_key("auto") && !p.contains_key("strict_steps") {
            return Err(CoreError::new(
                Code::InvalidInput,
                "params: auto or strict_steps is required",
            ));
        }
        person(ctx)?;
        let id = owned(&p, "id");
        let rev = params::int(&p, "expect_rev").unwrap_or(0);
        blocking(ctx, move |ctx| {
            let mode = if which == "priority" {
                crate::pacing::mode(&ctx)
            } else {
                String::new()
            };
            let mut conn = crate::db::open(&ctx)?;
            let run = match which {
                "priority" => crate::controls::priority(
                    &mut conn,
                    &id,
                    rev,
                    &owned(&p, "priority"),
                    &mode,
                    ctx.now,
                )?,
                "planner" => {
                    crate::controls::planner(&mut conn, &id, rev, &owned(&p, "planner"), ctx.now)?
                }
                _ => crate::controls::auto(
                    &mut conn,
                    &id,
                    rev,
                    p.get("auto").and_then(Value::as_bool),
                    p.get("strict_steps").and_then(Value::as_array).map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    }),
                    ctx.now,
                )?,
            };
            let value=run.entity_value();
            if which != "auto" {
                let mut events=vec![serde_json::json!({"type":"entity","data":{"kind":"run","id":run.id,"value":value}})];
                if which=="planner" {
                    let decision=serde_json::json!({"id":format!("dec_planner_{id}"),"runId":id,"planner":owned(&p,"planner"),"at":ctx.now});
                    events.push(serde_json::json!({"type":"entity","data":{"kind":"decision","id":decision["id"],"value":decision}}));
                }
                let _=pacer_store::publish(&ctx,&events);
            }
            Ok(value)
        })
        .await
    })
}
fn set_priority(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    setting(ctx, params, "priority")
}
fn set_planner(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    setting(ctx, params, "planner")
}
fn set_auto(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    setting(ctx, params, "auto")
}
fn seen(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let p = checked(params::GET, &params)?;
        person(ctx)?;
        let id = owned(&p, "id");
        blocking(ctx, move |ctx| {
            let mut conn = crate::db::open(&ctx)?;
            let run = crate::summary::seen(&mut conn, &id, ctx.now)?;
            Ok(published_entity(&ctx, &run))
        })
        .await
    })
}
pub const OPS: [NativeOp; 20] = [
    NativeOp {
        name: "run.set_priority",
        call: set_priority,
    },
    NativeOp {
        name: "run.set_planner",
        call: set_planner,
    },
    NativeOp {
        name: "run.set_auto",
        call: set_auto,
    },
    NativeOp {
        name: "run.seen",
        call: seen,
    },
    NativeOp {
        name: "run.decide",
        call: decide,
    },
    NativeOp {
        name: "run.pause",
        call: pause,
    },
    NativeOp {
        name: "run.resume",
        call: resume,
    },
    NativeOp {
        name: "run.set_budget",
        call: set_budget,
    },
    NativeOp {
        name: "run.retry_orchestrator",
        call: retry_orchestrator,
    },
    NativeOp {
        name: "run.submit_graph",
        call: submit_graph,
    },
    NativeOp {
        name: "run.sync_base",
        call: sync_base,
    },
    NativeOp {
        name: "run.start",
        call: start,
    },
    NativeOp {
        name: "run.get",
        call: get,
    },
    NativeOp {
        name: "run.list",
        call: list,
    },
    NativeOp {
        name: "run.answer",
        call: answer,
    },
    NativeOp {
        name: "run.stop",
        call: stop,
    },
    NativeOp {
        name: "step.result",
        call: result,
    },
    NativeOp {
        name: "step.skip",
        call: skip,
    },
    NativeOp {
        name: "step.retry",
        call: retry,
    },
    NativeOp {
        name: "run.choose",
        call: choose,
    },
];

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::absolute_repo;

    #[tokio::test]
    async fn choose_refuses_other_tree_revoked_and_work_grants_at_op() {
        use crate::engine::tests::{Fx, run_id};
        use pacer_foundation::api::Code;
        use serde_json::json;
        let fx = Fx::new();
        fx.add("id: pick\nversion: 1\nsteps:\n  choose:\n    type: choose_workflow\n    from: [pick]\n  done:\n    type: end\nedges:\n  - [choose, done]\n");
        let target = run_id(&fx.start("pick").unwrap());
        let other = run_id(&fx.start("pick").unwrap());
        pacer_lifecycle::AdmissionState::open(&fx.ctx.pacer_home).unwrap();
        let token = format!("prg_{}", "aa".repeat(32));
        let hash = pacer_lifecycle::work_grants::token_hash(&token);
        let conn = fx.conn();
        conn.execute("INSERT INTO work_grants(hash, task_id, attempt, expires, revoked, kind, conversation_id) VALUES (?, 'turn', 0, 2000, 0, 'run', ?)", rusqlite::params![hash, other]).unwrap();
        let params = json!({"id": target, "step": "choose", "workflow": "pick", "reason": "r"});
        let mut ctx = fx.ctx.clone();
        ctx.env.insert("PACER_RUN_GRANT".into(), token.clone());
        assert_eq!(
            super::choose(&ctx, params.clone()).await.unwrap_err().code,
            Code::NotAllowed
        );
        conn.execute(
            "UPDATE work_grants SET conversation_id = ?, revoked = 1 WHERE hash = ?",
            rusqlite::params![target, hash],
        )
        .unwrap();
        assert_eq!(
            super::choose(&ctx, params.clone()).await.unwrap_err().code,
            Code::NotAllowed
        );
        let work = format!("pwg_{}", "bb".repeat(32));
        let work_hash = pacer_lifecycle::work_grants::token_hash(&work);
        conn.execute("INSERT INTO work_grants(hash, task_id, attempt, expires, revoked, kind, conversation_id) VALUES (?, 'turn', 0, 2000, 0, 'work', '')", [&work_hash]).unwrap();
        ctx.env.insert("PACER_RUN_GRANT".into(), work);
        assert_eq!(
            super::choose(&ctx, params).await.unwrap_err().code,
            Code::NotAllowed
        );
    }

    #[test]
    fn a_relative_repo_is_resolved_against_the_caller_s_directory() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(cwd.join("checkout/sub")).unwrap();
        let own = cwd.join("checkout").to_string_lossy().into_owned();
        assert_eq!(absolute_repo(".", &cwd.join("checkout")), own);
        assert_eq!(absolute_repo("checkout", &cwd), own);
        assert_eq!(absolute_repo("checkout/sub/..", &cwd), own);
        assert_eq!(absolute_repo(&own, &cwd.join("elsewhere")), own);
        // Not a directory from here: a project key, kept as given.
        assert_eq!(absolute_repo("acme/widgets", &cwd), "acme/widgets");
    }

    #[test]
    fn the_stdio_door_resolves_a_relative_repo_and_the_service_refuses_it() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(cwd.join("checkout")).unwrap();
        let own = cwd.join("checkout").to_string_lossy().into_owned();
        // The stdio door: the caller's directory.
        assert_eq!(
            super::start_repo(".", &cwd.join("checkout"), false).unwrap(),
            own
        );
        assert_eq!(super::start_repo("checkout", &cwd, false).unwrap(), own);
        // The service (HTTP door): no caller directory.
        for relative in [".", "./checkout", "../x", "checkout"] {
            let e = super::start_repo(relative, &cwd, true).unwrap_err();
            assert_eq!(e.code, pacer_foundation::api::Code::InvalidInput);
            assert!(e.message.contains("is a relative path"), "{}", e.message);
        }
        assert_eq!(super::start_repo(&own, &cwd, true).unwrap(), own);
        assert_eq!(
            super::start_repo("acme/widgets", &cwd, true).unwrap(),
            "acme/widgets"
        );
    }
}
