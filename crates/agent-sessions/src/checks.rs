//! The checks of a task after its added agent sessions end (`src/session/agents-checks.ts`).
//!
//! An added session may change the checkout, so starting one invalidates the task's acceptance and
//! review and raises the task's check generation. Once the task and every added session have
//! settled, the service runs the acceptance again, in a run folder of its own so that a restarted
//! service finds the same run, and publishes the outcome with the diff. Until then the checkout
//! stays reserved for the task.
use crate::{Work, internal, locks};
use pacer_exec::verify::{ExecResult, ExecSpec, verify_repo_with};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
    lock::with_lock,
};
use pacer_session_host::run_dir::{RunSpec, SessionMode, start_run, stop_run};
use pacer_sessions::{
    agents::{
        AgentCheck, canonical, pending_agent_checks, reserved_agent_sessions, workspace_busy,
    },
    run::read_run,
};
use pacer_store::{StoreError, TaskStore, transition::Transition};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::Duration,
};

const TERMINAL: [&str; 6] = [
    "done",
    "partial",
    "failed",
    "limit",
    "stopped",
    "needs_input",
];

/// Creates the table, and the columns a database of an earlier version lacks.
fn schema(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS agent_session_checks(task TEXT PRIMARY KEY,generation INTEGER NOT NULL,verified INTEGER NOT NULL,checking INTEGER NOT NULL DEFAULT 0)")?;
    for (column, sql) in [
        (
            "workspace",
            "ALTER TABLE agent_session_checks ADD COLUMN workspace TEXT",
        ),
        (
            "cancelled",
            "ALTER TABLE agent_session_checks ADD COLUMN cancelled INTEGER NOT NULL DEFAULT 0",
        ),
    ] {
        let known: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('agent_session_checks') WHERE name=?)",
            [column],
            |r| r.get(0),
        )?;
        if !known {
            db.execute(sql, [])?;
        }
    }
    Ok(())
}

struct Row {
    generation: i64,
    verified: i64,
    checking: i64,
    cancelled: i64,
}

fn row(db: &Connection, task: &str) -> rusqlite::Result<Option<Row>> {
    db.query_row(
        "SELECT generation, verified, checking, cancelled FROM agent_session_checks WHERE task=?",
        [task],
        |r| {
            Ok(Row {
                generation: r.get(0)?,
                verified: r.get(1)?,
                checking: r.get(2)?,
                cancelled: r.get(3)?,
            })
        },
    )
    .optional()
}

fn sql(error: rusqlite::Error) -> StoreError {
    StoreError::Sql(error)
}

fn text<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn workspace(task: &Value) -> PathBuf {
    let path = text(task, "/worktree")
        .or_else(|| text(task, "/run/workdir"))
        .or_else(|| text(task, "/brief/repo"))
        .unwrap_or_default();
    canonical(Path::new(path))
}

fn terminal(task: &Value) -> bool {
    task["state"]
        .as_str()
        .is_some_and(|s| TERMINAL.contains(&s))
}

/// Any new attempt invalidates the older checks and the review. The caller owns the registry and
/// the task's clean lock.
/// `rev` is the revision the start was decided about: a task that changed since refuses it.
pub fn invalidate(ctx: &Ctx, store: &mut TaskStore, id: &str, rev: i64) -> Result<(), CoreError> {
    schema(store.connection().map_err(internal)?).map_err(internal)?;
    let task = store
        .read(id)
        .map_err(internal)?
        .ok_or_else(|| CoreError::new(Code::UnknownTask, format!("unknown task {id}")))?;
    let workspace = workspace(&task).display().to_string();
    store
        .update_admitted(id, rev, ctx.now, |db, t| {
            if row(db, id).map_err(sql)?.is_some_and(|r| r.checking != 0) {
                return Err(StoreError::Admission(
                    "Task checks are still running; wait before starting another session".into(),
                ));
            }
            db.execute("INSERT INTO agent_session_checks(task,generation,verified,workspace) VALUES(?1,1,0,?2) ON CONFLICT(task) DO UPDATE SET generation=generation+1,workspace=excluded.workspace", [id, &workspace]).map_err(sql)?;
            if let Some(result) = t["result"].as_object_mut() {
                result.remove("acceptance");
            }
            if let Some(t) = t.as_object_mut() {
                for key in ["review", "reviewRequest", "resolved", "dismissed"] {
                    t.remove(key);
                }
            }
            Ok(())
        })
        .map(|_| ())
        .map_err(crate::store_error)
}

fn check_dir(ctx: &Ctx, check: &AgentCheck) -> PathBuf {
    ctx.pacer_home
        .join("agent-checks")
        .join(&check.task)
        .join(check.generation.to_string())
}

fn private_dir(path: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

fn failed(text: &str) -> ExecResult {
    ExecResult {
        code: 127,
        stdout: String::new(),
        stderr: text.into(),
        timed_out: false,
    }
}

fn block_on<T>(future: impl Future<Output = T>) -> Result<T, CoreError> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(internal)?
        .block_on(future))
}

/// Runs the acceptance in the supervisor's run folder of this generation: a service that starts
/// again waits for the same run. The launch and a stop share the database's write lock, so neither
/// slips between the other's check and its effect.
fn acceptance(ctx: &Ctx, check: &AgentCheck, spec: &ExecSpec) -> ExecResult {
    let dir = check_dir(ctx, check);
    let launched = (|| -> Result<&'static str, StoreError> {
        let mut store = TaskStore::open(&ctx.pacer_home)?;
        let db = store.connection()?;
        db.execute_batch("BEGIN IMMEDIATE").map_err(sql)?;
        let outcome = (|| {
            let current = row(db, &check.task).map_err(sql)?.filter(|r| {
                r.generation == check.generation
                    && r.verified < check.generation
                    && r.cancelled < check.generation
            });
            if current.is_none() {
                return Ok("cancelled");
            }
            if !dir.exists() {
                private_dir(&dir)?;
                let started = json!({"startedAt": now_ms()}).to_string();
                pacer_foundation::fsutil::write_private(
                    &dir.join("check.json"),
                    started.as_bytes(),
                )?;
                let mut env: std::collections::BTreeMap<String, String> =
                    spec.env.clone().into_iter().collect();
                env.insert("HOME".into(), ctx.home.display().to_string());
                env.insert("PACER_HOME".into(), ctx.pacer_home.display().to_string());
                let run = RunSpec {
                    dir: dir.clone(),
                    argv: spec.argv.clone(),
                    cwd: spec.cwd.clone(),
                    env,
                    session: Some(SessionMode::Pipe),
                    ..RunSpec::default()
                };
                if start_run(&run).is_err() {
                    return Ok("failed");
                }
            }
            Ok("started")
        })();
        // Nothing was written; the transaction only held the writer.
        let _ = db.execute_batch("COMMIT");
        outcome
    })();
    match launched {
        Ok("started") => {}
        Ok("cancelled") => return failed("Task checks were stopped"),
        _ => return failed("Could not launch task checks"),
    }
    let Some(started) = std::fs::read(dir.join("check.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .and_then(|v| v["startedAt"].as_f64())
    else {
        return failed("Task check launch was interrupted; start a fresh conversation to retry");
    };
    let deadline = started + spec.timeout.as_secs_f64() * 1000.0;
    while read_run(&dir).alive && now_ms() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let timed_out = read_run(&dir).alive;
    if timed_out {
        let _ = block_on(stop_run(&dir, 2000));
    }
    let read = |name: &str| {
        std::fs::read(dir.join(name)).map_or_else(
            |_| String::new(),
            |raw| String::from_utf8_lossy(&raw).into_owned(),
        )
    };
    ExecResult {
        code: read_run(&dir)
            .exit
            .and_then(|code| i32::try_from(code).ok())
            .unwrap_or(127),
        stdout: read("stdout"),
        stderr: read("stderr"),
        timed_out,
    }
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| (d.as_secs_f64() * 1000.0).floor())
}

/// Checks every task whose added sessions have all ended (`settleAgentSessionChecks`).
pub fn settle(ctx: &Ctx) -> Result<(), CoreError> {
    for check in pending_agent_checks(ctx)? {
        // A reserved update runs no checks: they stay pending for the pass after it.
        let id = format!("agent-check-{}", check.task);
        let Ok(_work) = Work::begin(ctx, &id, "Checking task after agent sessions") else {
            return Ok(());
        };
        with_lock(ctx, &format!("clean-{}", check.task), locks(), || {
            settle_one(ctx, &check)
        })
        .map_err(internal)??;
    }
    Ok(())
}

fn settle_one(ctx: &Ctx, check: &AgentCheck) -> Result<(), CoreError> {
    let id = check.task.as_str();
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    let Some(task) = store.read(id).map_err(internal)? else {
        return Ok(());
    };
    if !terminal(&task)
        || reserved_agent_sessions(ctx)?
            .iter()
            .any(|s| s.task_id == id)
    {
        return Ok(());
    }
    let here = workspace(&task);
    if check
        .workspace
        .as_deref()
        .is_some_and(|w| Path::new(w) != here)
    {
        return Ok(());
    }
    schema(store.connection().map_err(internal)?).map_err(internal)?;
    let claimed = with_lock(ctx, "agent-sessions", locks(), || {
        with_lock(ctx, "session-create", locks(), || {
            let same = store.read(id).map_err(internal)?.map(|t| t["rev"].clone())
                == Some(task["rev"].clone());
            if !same || workspace_busy(ctx, &here, Some(id))? {
                return Ok(false);
            }
            // `checking` left by a service that died is taken over: the run folder is the same.
            let db = store.connection().map_err(internal)?;
            let open = "task=?1 AND generation=?2 AND verified<generation AND cancelled<generation";
            db.execute(
                &format!("UPDATE agent_session_checks SET checking=1 WHERE {open}"),
                rusqlite::params![id, check.generation],
            )
            .map(|rows| rows == 1)
            .map_err(internal)
        })
        .map_err(internal)?
    })
    .map_err(internal)??;
    if !claimed {
        return Ok(());
    }
    let release = |store: &mut TaskStore| -> Result<(), CoreError> {
        let db = store.connection().map_err(internal)?;
        db.execute(
            "UPDATE agent_session_checks SET verified=generation,checking=0 WHERE task=?1 AND generation=?2",
            rusqlite::params![id, check.generation],
        )
        .map(|_| ())
        .map_err(internal)
    };
    if task["state"] == "stopped" {
        return release(&mut store);
    }
    let brief = &task["brief"];
    let verification = verify_repo_with(
        &here.to_string_lossy(),
        brief["acceptance"].as_str(),
        &ctx.env,
        Duration::from_secs_f64(brief["acceptanceTimeoutMin"].as_f64().unwrap_or(10.0) * 60.0),
        brief["pipefail"] == true,
        &|spec| acceptance(ctx, check, spec),
    );
    let mut seen = task.clone();
    seen["worktree"] = json!(here);
    if seen["run"].is_object() {
        seen["run"]["workdir"] = json!(here);
    }
    pacer_task_files::persist_task_diff(&ctx.pacer_home, &seen, &pacer_task_files::CommandGit)
        .map_err(internal)?;
    with_lock(ctx, "agent-sessions", locks(), || {
        publish(ctx, &mut store, &task, check, &verification.to_json())
    })
    .map_err(internal)?
}

/// Publishes the outcome, unless the check was stopped or the task moved on; then the next pass
/// checks it again.
fn publish(
    ctx: &Ctx,
    store: &mut TaskStore,
    task: &Value,
    check: &AgentCheck,
    verification: &Value,
) -> Result<(), CoreError> {
    let id = check.task.as_str();
    let generation = check.generation;
    let live = "task=?1 AND generation=?2 AND verified<generation";
    let now = row(store.connection().map_err(internal)?, id).map_err(internal)?;
    if now
        .as_ref()
        .is_some_and(|r| r.generation == generation && r.cancelled >= generation)
    {
        return Ok(());
    }
    let refused = verification["acceptance"]["passed"] == false;
    let apply = |db: &Connection, t: &mut Value| -> Result<(), StoreError> {
        let verified = db
            .execute(
                &format!("UPDATE agent_session_checks SET verified=generation,checking=0 WHERE {live} AND cancelled<generation"),
                rusqlite::params![id, generation],
            )
            .map_err(sql)?;
        if verified != 1 {
            return Err(StoreError::Conflict);
        }
        if !t["result"].is_object() {
            t["result"] = json!({"status": t["state"], "executor": null, "model": null,
                "report": "Agent sessions ended", "backend": "direct"});
        }
        for (key, value) in verification.as_object().into_iter().flatten() {
            t["result"][key] = value.clone();
        }
        if refused {
            t["state"] = json!("partial");
            t["result"]["status"] = json!("partial");
        }
        Ok(())
    };
    let rev = task["rev"].as_i64().unwrap_or(0);
    let named = (refused && task["state"] != "partial").then_some(Transition::AgentCheckFail);
    match store.update_admitted_as(id, rev, ctx.now, named, apply) {
        Ok(_) => Ok(()),
        // The task changed while it was checked: a new generation checks what is there now.
        Err(StoreError::Conflict) => {
            let db = store.connection().map_err(internal)?;
            db.execute(
                &format!(
                    "UPDATE agent_session_checks SET generation=generation+1,checking=0 WHERE {live}"
                ),
                rusqlite::params![id, generation],
            )
            .map(|_| ())
            .map_err(internal)
        }
        Err(error) => Err(internal(error)),
    }
}

/// One pass at a time per home, off the service's loop: a check can take minutes.
pub fn supervise(ctx: &Ctx) {
    static RUNNING: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);
    let running = || RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    if pending_agent_checks(ctx).is_ok_and(|checks| checks.is_empty())
        || !running()
            .get_or_insert_default()
            .insert(ctx.pacer_home.clone())
    {
        return;
    }
    let owned = ctx.clone();
    let spawned = std::thread::Builder::new()
        .name("agent-checks".into())
        .spawn(move || {
            if let Err(error) = settle(&owned) {
                eprintln!("pacer: task agent checks remain pending: {}", error.message);
            }
            running().get_or_insert_default().remove(&owned.pacer_home);
        });
    if spawned.is_err() {
        running().get_or_insert_default().remove(&ctx.pacer_home);
    }
}

/// Stops the checks of `task` before its checkout is given back (`stopAgentSessionChecks`).
pub(crate) async fn stop(ctx: &Ctx, task: &str) -> Result<(), CoreError> {
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    schema(store.connection().map_err(internal)?).map_err(internal)?;
    for check in pending_agent_checks(ctx)?
        .into_iter()
        .filter(|c| c.task == task)
    {
        // Recorded first, for this generation only: a later retry is never cancelled.
        store
            .connection()
            .map_err(internal)?
            .execute(
                "UPDATE agent_session_checks SET cancelled=?2 WHERE task=?1 AND generation=?2 AND verified<generation",
                rusqlite::params![task, check.generation],
            )
            .map_err(internal)?;
        let dir = check_dir(ctx, &check);
        if read_run(&dir).alive {
            stop_run(&dir, 2000).await.map_err(internal)?;
        }
        if read_run(&dir).alive {
            return Err(CoreError::new(
                Code::Conflict,
                "Task checks could not be stopped; checkout remains reserved",
            ));
        }
        // The supervisor may still be saving the diff after its child ended: the reservation ends
        // with that whole pass.
        pacer_foundation::lock::with_lock_async(ctx, &format!("clean-{task}"), locks(), || async {
            store
                .connection()
                .map_err(internal)?
                .execute(
                    "UPDATE agent_session_checks SET verified=generation,checking=0 WHERE task=?1 AND generation=?2",
                    rusqlite::params![task, check.generation],
                )
                .map_err(internal)
        })
        .await
        .map_err(internal)??;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_task_that_changed_since_it_was_asked_about_keeps_its_review() {
        let home = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            home.path().into(),
            home.path().into(),
            Default::default(),
            5.0,
        );
        let id = "t-20261223-120000-abcd";
        let mut store = TaskStore::open(home.path()).unwrap();
        store
            .insert(
                &json!({"id": id, "rev": 1, "state": "done", "createdAt": 1, "attempts": [],
                    "brief": {"goal": "g", "repo": "/r"}, "review": {"accepted": true}}),
                1.0,
            )
            .unwrap();
        let asked = store.read(id).unwrap().unwrap()["rev"].as_i64().unwrap();
        store
            .update(id, asked, 2.0, |t| t["title"] = json!("changed"))
            .unwrap();
        let error = invalidate(&ctx, &mut store, id, asked).unwrap_err();
        assert_eq!(error.code, Code::Conflict);
        assert!(store.read(id).unwrap().unwrap()["review"].is_object());
        assert!(pending_agent_checks(&ctx).unwrap().is_empty());
        invalidate(&ctx, &mut store, id, asked + 1).unwrap();
        assert!(store.read(id).unwrap().unwrap().get("review").is_none());
        assert_eq!(pending_agent_checks(&ctx).unwrap().len(), 1);
    }
}
