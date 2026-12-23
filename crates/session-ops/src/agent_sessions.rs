//! `session.agent.create`, `.end`, `.retry` and `.resume` (`src/session/agents.ts`): further
//! interactive agents in the checkout of a task, each in a terminal of its own.
//!
//! A session keeps one row in `agent_sessions` and one run folder per attempt. The row is written
//! before the process starts, so an attempt whose start is uncertain is never started twice. A
//! policy is asked before any lock on the task; what it decided from is compared again under them.
#![allow(clippy::result_large_err)]
use crate::{
    agent_checks,
    conversation::{internal, invalid, refused, text},
    conversation_launch::{self, PreparedLaunch},
    conversation_liveness::{Liveness, observe},
    conversation_prepare::{self as preparation, Executor, Need},
    session_policy::{self, Amend, Asked},
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
    lock::with_lock_async,
};
use pacer_routing::{
    capacity::{SLOT_STATES, SlotUse, slot_block},
    machine::Signals,
    runner::runner_host,
};
use pacer_session_host::run_dir::{start_run, stop_run_recovered};
use pacer_sessions::{
    agents::{
        StoredAgentSession, active_agent_sessions, agent_checks_pending, canonical,
        get_agent_session, workspace_busy,
    },
    run::read_run,
};
use pacer_store::{TaskFilter, TaskStore};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};

const MAX_ACTIVE: usize = 16;
const START_FAILED: &str =
    "Could not launch agent session. Check the selected account and agent installation.";

fn conflict(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::Conflict, message)
}

fn sha(text: &str) -> String {
    format!("{:x}", Sha256::digest(text))
}

/// Holds one named lock around `f`, as `withLock(.., {staleMs: 600000})`.
async fn locked<T, F: Future<Output = Result<T, CoreError>>>(
    ctx: &Ctx,
    name: &str,
    f: impl FnOnce() -> F,
) -> Result<T, CoreError> {
    with_lock_async(ctx, name, agent_checks::locks(), f)
        .await
        .map_err(internal)?
}

/// Creates what is missing. A complete schema is only read: an operation that has nothing to write
/// yet must not wait for the database's one writer.
fn schema(db: &Connection) -> rusqlite::Result<()> {
    let complete: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='trigger' AND name='agent_session_revision_delete')",
        [],
        |r| r.get(0),
    )?;
    if complete {
        return Ok(());
    }
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS agent_sessions (id TEXT PRIMARY KEY, task TEXT NOT NULL, request_id TEXT NOT NULL UNIQUE, payload TEXT NOT NULL, record TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS agent_session_revision(id INTEGER PRIMARY KEY CHECK(id=1),generation INTEGER NOT NULL);
INSERT OR IGNORE INTO agent_session_revision VALUES(1,0);",
    )?;
    for action in ["INSERT", "UPDATE", "DELETE"] {
        db.execute_batch(&format!(
            "CREATE TRIGGER IF NOT EXISTS agent_session_revision_{} AFTER {action} ON agent_sessions BEGIN UPDATE agent_session_revision SET generation=generation+1 WHERE id=1; END",
            action.to_lowercase()
        ))?;
    }
    Ok(())
}

fn open(ctx: &Ctx) -> Result<TaskStore, CoreError> {
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    schema(store.connection().map_err(internal)?).map_err(internal)?;
    Ok(store)
}

fn owner(store: &mut TaskStore, id: &str) -> Result<Value, CoreError> {
    let task = if pacer_store::is_task_id(id) {
        store.read(id).map_err(internal)?
    } else {
        None
    };
    task.ok_or_else(|| CoreError::new(Code::UnknownTask, format!("unknown task {id}")))
}

fn parse(record: &str) -> Result<StoredAgentSession, CoreError> {
    serde_json::from_str(record).map_err(|_| conflict("Session reservations could not be read"))
}

fn stored(store: &mut TaskStore, task: &str, id: &str) -> Result<StoredAgentSession, CoreError> {
    owner(store, task)?;
    let record: Option<String> = store
        .connection()
        .map_err(internal)?
        .query_row(
            "SELECT record FROM agent_sessions WHERE id=? AND task=?",
            [id, task],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    parse(&record.ok_or_else(|| invalid("Agent session does not belong to this task"))?)
}

fn save(store: &mut TaskStore, s: &StoredAgentSession) -> Result<(), CoreError> {
    let record = serde_json::to_string(s).map_err(internal)?;
    store
        .connection()
        .map_err(internal)?
        .execute(
            "UPDATE agent_sessions SET record=? WHERE id=? AND task=?",
            [&record, &s.id, &s.task_id],
        )
        .map(|_| ())
        .map_err(internal)
}

fn run_dir(ctx: &Ctx, s: &StoredAgentSession) -> PathBuf {
    ctx.pacer_home
        .join("agent-sessions")
        .join(&s.id)
        .join(s.attempt.to_string())
}

fn private_dir(dir: &Path) -> Result<(), CoreError> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(internal)
}

/// The current attempt's entry, with only what is known of it.
fn attempt(s: &StoredAgentSession) -> Value {
    let mut entry = json!({"number": s.attempt, "state": s.state});
    if let Some(id) = &s.native_id {
        entry["nativeId"] = json!(id);
    }
    if let Some(error) = &s.error {
        entry["error"] = json!(error);
    }
    entry
}

fn note_attempt(s: &mut StoredAgentSession) {
    let entry = attempt(s);
    match s.attempts.last_mut() {
        Some(last) if last["number"] == s.attempt => *last = entry,
        _ => s.attempts.push(entry),
    }
}

fn testing(task: &Value) -> bool {
    task["state"] == "running" && task["progress"]["phase"] == "testing"
}

/// `taskAgentWorkspace`: the checkout an added agent shares with its task.
async fn task_workspace(ctx: &Ctx, task: &Value) -> Result<PathBuf, CoreError> {
    let named = ["/executor", "/requestedExecutor", "/result/executor"]
        .iter()
        .find_map(|pointer| task.pointer(pointer).and_then(Value::as_str));
    let backend = |pointer: &str| task.pointer(pointer).and_then(Value::as_str);
    if task["run"]["host"].as_str().is_some_and(|h| !h.is_empty())
        || named.and_then(runner_host).is_some()
        || backend("/backend") == Some("orca")
        || backend("/result/backend") == Some("orca")
    {
        return Err(refused(
            "Additional agents require a local built-in workspace",
        ));
    }
    if backend("/backend").or_else(|| backend("/result/backend")) != Some("direct") {
        return Err(conflict(
            "Wait for a confirmed local task backend before adding a session",
        ));
    }
    let worktree = text(task, "worktree");
    if worktree.is_empty() {
        return Err(conflict(
            "Wait for the task workspace to be established before adding a session",
        ));
    }
    let cwd = std::fs::canonicalize(worktree).map_err(|_| {
        conflict("The task workspace is unavailable; restore it before starting a session")
    })?;
    let mut common = Vec::new();
    for path in [Path::new(text(&task["brief"], "repo")), &cwd] {
        let args = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
        let dir = preparation::git(ctx, path, &args).await.unwrap_or_default();
        common.push(canonical(Path::new(dir.trim())));
    }
    if common[0].as_os_str().is_empty() || common[0] != common[1] {
        return Err(conflict(
            "The task workspace no longer belongs to its repository; restore it before starting a session",
        ));
    }
    Ok(cwd)
}

/// What the policy decided from: the task, the strategy and the folders it was told about.
struct Admission {
    task: String,
    cwd: PathBuf,
    context: Value,
    folders: Vec<(PathBuf, Option<(u64, u64)>)>,
}

fn folder(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_dir())?;
    Some((meta.dev(), meta.ino()))
}

fn context(ctx: &Ctx, task: &str) -> Result<Value, CoreError> {
    let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home).map_err(internal)?;
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    Ok(json!([owner(&mut store, task)?, strategy]))
}

impl Admission {
    async fn prepare(ctx: &Ctx, s: &StoredAgentSession) -> Result<Self, CoreError> {
        let context = context(ctx, &s.task_id)?;
        let mut folders = Vec::new();
        for path in [&s.cwd, &PathBuf::from(text(&context[0]["brief"], "repo"))] {
            let seen = folder(path)
                .ok_or_else(|| invalid(format!("repo does not exist: {}", path.display())))?;
            folders.push((path.clone(), Some(seen)));
        }
        session_policy::admit(
            ctx,
            Asked {
                task: &s.task_id,
                goal: &json!(s.request),
                repo: &s.cwd.display().to_string(),
                kind: context[0]["kind"].clone(),
                executor: &s.executor,
                placement: "current",
            },
            Amend::Strict,
        )
        .await?;
        let admission = Self {
            task: s.task_id.clone(),
            cwd: s.cwd.clone(),
            context,
            folders,
        };
        admission.revalidate(ctx)?;
        Ok(admission)
    }

    fn revalidate(&self, ctx: &Ctx) -> Result<(), CoreError> {
        if self
            .folders
            .iter()
            .any(|(path, seen)| folder(path) != *seen)
        {
            return Err(conflict("Repository changed during delegation admission"));
        }
        if context(ctx, &self.task).is_ok_and(|now| now == self.context) {
            return Ok(());
        }
        Err(conflict("Policy context changed"))
    }

    /// The last check before an effect: the checkout is still the task's.
    async fn confirm(&self, ctx: &Ctx) -> Result<(), CoreError> {
        let current = task_workspace(ctx, &owner(&mut open(ctx)?, &self.task)?).await;
        if current.ok().as_ref() != Some(&self.cwd) {
            return Err(conflict("Session workspace changed during admission"));
        }
        self.revalidate(ctx)
    }
}

/// `agentAccountKey`, and the folders the account's CLI uses. The text that is hashed is the
/// TypeScript one: a session it started resumes here.
fn account_key(ctx: &Ctx, account: &Value, e: &Executor) -> String {
    let field = |name: &str| account.get(name).cloned().unwrap_or(Value::Null);
    let mut parts: Vec<String> = [
        ("agent", json!(e.agent)),
        ("name", field("name")),
        ("kind", field("kind")),
        ("source", field("source")),
        ("home", field("home")),
        ("orcaAccount", field("orcaAccount")),
        ("provider", field("provider")),
    ]
    .iter()
    .map(|(name, value)| format!("\"{name}\":{value}"))
    .collect();
    if let Some(connection) = account["connection"].as_object() {
        let part = |name: &str| connection.get(name).cloned().unwrap_or(Value::Null);
        parts.push(format!(
            "\"connection\":{{\"api\":{},\"base_url\":{},\"key\":{}}}",
            part("api"),
            part("base_url"),
            part("key")
        ));
    }
    let home = ctx.home.display().to_string();
    let env = |name: &str| e.env.get(name).cloned();
    sha(&json!([
        sha(&format!("{{{}}}", parts.join(","))),
        env("CODEX_HOME").unwrap_or_else(|| home.clone()),
        env("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home.clone()),
        env("OPENCODE_CONFIG"),
    ])
    .to_string())
}

/// `launchAgentSession`: everything a start needs, before anything is written.
async fn prepare(
    ctx: &Ctx,
    s: &StoredAgentSession,
    resume: bool,
) -> Result<PreparedLaunch, CoreError> {
    let prepared =
        preparation::prepare(ctx, &json!({"repo": s.cwd, "executor": s.executor})).await?;
    let known = prepared["executors"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| e["id"] == s.executor.as_str());
    if !known
        .is_some_and(|e| e["available"] == true && (!resume || e["capabilities"]["resume"] == true))
    {
        return Err(refused(
            known
                .and_then(|e| e["reason"].as_str())
                .unwrap_or("This agent cannot start this session"),
        ));
    }
    let mut executor = preparation::executor(ctx, &s.executor, &s.cwd, Need::Launch)?;
    if resume {
        // A resumed session keeps the model it started with, whatever the runner names now.
        preparation::use_model(
            &mut executor,
            s.model.as_ref().and_then(Value::as_str).map(str::to_owned),
        )?;
    }
    let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home).map_err(internal)?;
    let account = pacer_lifecycle::resolve_runner(&strategy, &s.executor)
        .map(|r| strategy["accounts"][text(r, "account")].clone())
        .unwrap_or_default();
    executor.account_key = account_key(ctx, &account, &executor);
    if resume && s.account_key.as_deref() != Some(executor.account_key.as_str()) {
        return Err(conflict(
            "The session account changed; restore it before resuming",
        ));
    }
    let as_task = json!({"id": s.id, "worktree": s.cwd, "brief": {"goal": s.request}});
    let identity = s.native_id.as_deref().filter(|_| resume);
    conversation_launch::prepare(ctx, &as_task, &run_dir(ctx, s), executor, identity).await
}

/// `slotBlock` with the machine guard, counting every live agent session but `except`.
fn slot_reason(
    ctx: &Ctx,
    store: &mut TaskStore,
    executor: &str,
    except: Option<&str>,
) -> Result<(), CoreError> {
    let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home).map_err(internal)?;
    let tasks = store
        .list(&TaskFilter {
            states: Some(SLOT_STATES),
            ..TaskFilter::default()
        })
        .map_err(internal)?;
    let mut used = SlotUse::from_tasks(&tasks);
    for s in active_agent_sessions(ctx) {
        if except != Some(s.id.as_str()) {
            *used.by_executor.entry(s.executor).or_default() += 1;
            used.local += 1;
        }
    }
    match slot_block(&strategy, executor, &used, Some(&signals(ctx))) {
        Some(block) => Err(conflict(block.text())),
        None => Ok(()),
    }
}

/// The host's load; a `test-seams` build reads the file the drain reads (`.test-machine.json`).
fn signals(_ctx: &Ctx) -> Signals {
    #[cfg(feature = "test-seams")]
    if let Some(value) = std::fs::read(_ctx.pacer_home.join(".test-machine.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
    {
        return Signals {
            memory_pressure: value["pressure"]
                .as_i64()
                .and_then(pacer_routing::machine::Pressure::from_level),
            load_per_core: value["load_per_core"].as_f64(),
        };
    }
    pacer_routing::machine::system_signals()
}

fn admissible(ctx: &Ctx, task: &Value, cwd: &Path, verb: &str) -> Result<(), CoreError> {
    if testing(task) {
        return Err(conflict(format!(
            "Task checks are running; wait before {verb} session"
        )));
    }
    if workspace_busy(ctx, cwd, task["id"].as_str()) {
        return Err(conflict("Another task owns this checkout"));
    }
    Ok(())
}

fn too_many(ctx: &Ctx) -> Result<(), CoreError> {
    if active_agent_sessions(ctx).len() >= MAX_ACTIVE {
        return Err(refused(
            "Too many active agent sessions; end one before starting another",
        ));
    }
    Ok(())
}

/// Starts the attempt the row already names and records what came of it.
fn start(
    ctx: &Ctx,
    store: &mut TaskStore,
    s: &mut StoredAgentSession,
    launch: PreparedLaunch,
) -> Result<Value, CoreError> {
    s.native_id = launch.identity;
    s.account_key = Some(launch.account_key);
    s.model = Some(json!(launch.model));
    note_attempt(s);
    save(store, s)?;
    match start_run(&launch.spec) {
        Ok(_) => {
            s.state = "running".into();
            s.error = None;
        }
        Err(error) => {
            // The reason can name the account's files; it stays in the service log.
            eprintln!("pacer: agent session {} did not start: {error}", s.id);
            s.state = "failed".into();
            s.error = Some(START_FAILED.into());
        }
    }
    note_attempt(s);
    save(store, s)?;
    get_agent_session(ctx, &s.task_id, &s.id)
}

/// `createAgentSession`.
pub async fn create(ctx: &Ctx, params: &Value) -> Result<Value, CoreError> {
    let (task_id, request) = (text(params, "task_id"), text(params, "request"));
    let (request_id, executor) = (text(params, "request_id"), text(params, "executor"));
    if request.trim().is_empty() {
        return Err(invalid("A request and request ID are required"));
    }
    let payload = sha(&json!([task_id, executor, request]).to_string());
    locked(ctx, "agent-admission", || async {
        let mut store = open(ctx)?;
        let task = owner(&mut store, task_id)?;
        let db = store.connection().map_err(internal)?;
        let previous: Option<(String, String)> = db
            .query_row(
                "SELECT payload, record FROM agent_sessions WHERE request_id=?",
                [request_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(internal)?;
        if let Some((known, record)) = previous {
            if known != payload {
                return Err(conflict("Session request ID was used with different details"));
            }
            let s = parse(&record)?;
            return get_agent_session(ctx, &s.task_id, &s.id);
        }
        let ordinal: i64 = db
            .query_row(
                "SELECT count(*) FROM agent_sessions WHERE task=?",
                [task_id],
                |r| r.get(0),
            )
            .map_err(internal)?;
        let mut s = StoredAgentSession {
            id: uuid::Uuid::new_v4().to_string(),
            task_id: task_id.into(),
            ordinal: ordinal.unsigned_abs() + 1,
            executor: executor.into(),
            request: request.into(),
            cwd: task_workspace(ctx, &task).await?,
            created_at: ctx.now,
            rev: 1,
            attempt: 1,
            native_id: None,
            state: "starting".into(),
            attempts: vec![json!({"number": 1, "state": "starting"})],
            error: None,
            account_key: None,
            model: None,
        };
        let admission = Admission::prepare(ctx, &s).await?;
        let (clean, store, s) = (format!("clean-{task_id}"), &mut store, &mut s);
        locked(ctx, &clean, || async {
            locked(ctx, "agent-sessions", || async {
                locked(ctx, "session-create", || async {
                    admission.revalidate(ctx)?;
                    admissible(ctx, &task, &s.cwd, "starting another")?;
                    too_many(ctx)?;
                    private_dir(&run_dir(ctx, s))?;
                    let launch = prepare(ctx, s, false).await?;
                    locked(ctx, "slots", || async {
                        admission.confirm(ctx).await?;
                        let current = owner(store, task_id)?;
                        admissible(ctx, &current, &s.cwd, "starting another")?;
                        too_many(ctx)?;
                        slot_reason(ctx, store, &s.executor, None)?;
                        agent_checks::invalidate(ctx, store, task_id)?;
                        let record = serde_json::to_string(s).map_err(internal)?;
                        store
                            .connection()
                            .map_err(internal)?
                            .execute(
                                "INSERT INTO agent_sessions(id,task,request_id,payload,record) VALUES(?,?,?,?,?)",
                                [&s.id, &s.task_id, request_id, &payload, &record],
                            )
                            .map_err(internal)?;
                        start(ctx, store, s, launch)
                    })
                    .await
                })
                .await
            })
            .await
        })
        .await
    })
    .await
}

/// Stops the session's process and confirms that it is gone.
async fn stop_process(ctx: &Ctx, dir: &Path) -> Result<(), CoreError> {
    let run = read_run(dir);
    if run.exit.is_some() || !dir.exists() {
        return Ok(());
    }
    let mut state = observe(ctx, dir, run.pid)?;
    if state == Liveness::Unknown {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        state = observe(ctx, dir, run.pid)?;
    }
    match state {
        Liveness::Alive(pid) => stop_run_recovered(dir, pid, 2000)
            .await
            .map(|_| ())
            .map_err(internal),
        Liveness::Dead => Ok(()),
        Liveness::Unknown => Err(conflict(
            "Session stop identity is unknown; retry to finish stopping",
        )),
    }
}

async fn finish(
    ctx: &Ctx,
    store: &mut TaskStore,
    s: &mut StoredAgentSession,
) -> Result<(), CoreError> {
    let native = native_id(ctx, s);
    stop_process(ctx, &run_dir(ctx, s)).await?;
    s.state = "ended".into();
    s.native_id = native;
    s.rev += 1;
    s.error = None;
    note_attempt(s);
    save(store, s)
}

/// The identity the agent reported, else the one it was started with.
fn native_id(ctx: &Ctx, s: &StoredAgentSession) -> Option<String> {
    std::fs::read_to_string(run_dir(ctx, s).join("agent-session-id"))
        .ok()
        .map(|id| id.trim().to_owned())
        .filter(|id| pacer_sessions::params::valid_session_id(id))
        .or_else(|| s.native_id.clone())
}

/// `changeAgentSession`: `end`, `retry` or `resume`.
pub async fn change(ctx: &Ctx, params: &Value, action: &str) -> Result<Value, CoreError> {
    let (task_id, id) = (text(params, "task_id"), text(params, "id"));
    let expected = params["expect_rev"].as_u64();
    let changed = || conflict("Session changed; refresh and try again");
    let resume = action == "resume";
    locked(ctx, "agent-admission", || async {
        let mut store = open(ctx)?;
        let mut next = stored(&mut store, task_id, id)?;
        if Some(next.rev) != expected {
            return Err(changed());
        }
        next.native_id = native_id(ctx, &next).filter(|_| resume);
        next.attempt += 1;
        let admission = if action == "end" {
            None
        } else {
            Some(Admission::prepare(ctx, &next).await?)
        };
        let (clean, store, next) = (format!("clean-{task_id}"), &mut store, &next);
        locked(ctx, &clean, || async {
            locked(ctx, "agent-sessions", || async {
                locked(ctx, "session-create", || async {
                    let mut s = stored(store, task_id, id)?;
                    if Some(s.rev) != expected {
                        return Err(changed());
                    }
                    let Some(admission) = admission else {
                        finish(ctx, store, &mut s).await?;
                        return get_agent_session(ctx, task_id, id);
                    };
                    let task = owner(store, task_id)?;
                    if testing(&task) {
                        return Err(conflict(
                            "Task checks are running; wait before restarting a session",
                        ));
                    }
                    if task_workspace(ctx, &task).await? != s.cwd {
                        return Err(conflict(
                            "The task workspace changed; restore it before restarting this session",
                        ));
                    }
                    admissible(ctx, &task, &s.cwd, "restarting a")?;
                    if read_run(&run_dir(ctx, &s)).alive {
                        return Err(conflict(
                            "Session is still running; end it before restarting",
                        ));
                    }
                    if resume && next.native_id.is_none() {
                        return Err(refused(
                            "The agent did not report a resumable session identity",
                        ));
                    }
                    too_many(ctx)?;
                    admission.revalidate(ctx)?;
                    private_dir(&run_dir(ctx, next))?;
                    let launch = prepare(ctx, next, resume).await?;
                    let s = &mut s;
                    locked(ctx, "slots", || async {
                        admission.confirm(ctx).await?;
                        if Some(stored(store, task_id, id)?.rev) != expected {
                            return Err(changed());
                        }
                        let current = owner(store, task_id)?;
                        admissible(ctx, &current, &s.cwd, "restarting a")?;
                        slot_reason(ctx, store, &s.executor, Some(&s.id))?;
                        if s.state != "failed" {
                            s.state = "ended".into();
                        }
                        s.native_id = native_id(ctx, s);
                        note_attempt(s);
                        agent_checks::invalidate(ctx, store, task_id)?;
                        s.native_id = next.native_id.clone();
                        s.attempt += 1;
                        s.rev += 1;
                        s.state = "starting".into();
                        s.error = None;
                        s.attempts
                            .push(json!({"number": s.attempt, "state": s.state}));
                        save(store, s)?;
                        start(ctx, store, s, launch)
                    })
                    .await
                })
                .await
            })
            .await
        })
        .await
    })
    .await
}

/// Whether stopping `task` has to end added sessions or their checks.
fn held(ctx: &Ctx, task: &str) -> bool {
    agent_checks_pending(ctx, task) || active_agent_sessions(ctx).iter().any(|s| s.task_id == task)
}

async fn release(ctx: &Ctx, task: &str) -> Result<(), CoreError> {
    locked(ctx, "agent-sessions", || async {
        let mut store = open(ctx)?;
        for mut s in active_agent_sessions(ctx) {
            if s.task_id == task {
                finish(ctx, &mut store, &mut s).await?;
            }
        }
        Ok(())
    })
    .await?;
    agent_checks::stop(ctx, task).await
}

/// The part of `taskStop` that ends a task's added sessions and their checks. Call it once the
/// stop of the task itself is recorded. A task that had settled becomes stopped and is returned;
/// the processes are ended beside the caller.
pub fn task_stopped(ctx: &Ctx, task: &str) -> Result<Option<Value>, CoreError> {
    if !held(ctx, task) {
        return Ok(None);
    }
    let mut store = open(ctx)?;
    let settled = !matches!(
        text(&owner(&mut store, task)?, "state"),
        "queued" | "running" | "stopped"
    );
    let stopped = if settled {
        let written = store.update_current(task, ctx.now, |t| {
            t["state"] = json!("stopped");
            if t["result"].is_object() {
                t["result"]["status"] = json!("stopped");
            }
            Ok(())
        });
        Some(written.map_err(crate::conversation::store_error)?)
    } else {
        None
    };
    let (ctx, task) = (ctx.clone(), task.to_owned());
    std::thread::Builder::new()
        .name("agent-stop".into())
        .spawn(move || {
            let ended = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(internal)
                .and_then(|runtime| runtime.block_on(release(&ctx, &task)));
            if let Err(error) = ended {
                eprintln!(
                    "pacer: could not stop task agent sessions: {}",
                    error.message
                );
            }
        })
        .map_err(internal)?;
    Ok(stopped)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// The hashes `launchAgentSession` of the TypeScript release stores for these accounts.
    #[test]
    fn a_session_the_typescript_release_started_keeps_its_account_key() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("strategy.yaml"),
            "planner: codex\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\n  work: {kind: claude, home: /home/u/w}\n  ep:\n    kind: endpoint\n    usage: unmetered\n    connection:\n      api: openai-compatible\n      base_url: https://example.test/v1\n      key: file\n      models: [{id: m1, context: 1000, output: 100, tools: true}]\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n",
        )
        .unwrap();
        let ctx = Ctx::with(
            "/home/u".into(),
            home.path().into(),
            Default::default(),
            1.0,
        );
        let strategy = pacer_config::strategy::load_strategy(home.path()).unwrap();
        for (agent, name, env, want) in [
            (
                "claude-code",
                "claude",
                None,
                "853e1fb1ad3397607da6e0b28dff19607d8a9b9e300d8495d66b908e97d4198e",
            ),
            (
                "claude-code",
                "work",
                Some(("CLAUDE_CONFIG_DIR", "/home/u/w")),
                "b43a40aa2ac4a33666496de4c6d37bff9ac9f33c8661c1283ae2bf513bab528e",
            ),
            (
                "opencode",
                "ep",
                Some(("OPENCODE_CONFIG", "/p/opencode.json")),
                "578f0d90c86f86fc711ee681229da41934e68a4cb439089e3d24560400cba930",
            ),
        ] {
            let executor = Executor {
                agent: agent.into(),
                binary: String::new(),
                model: None,
                env: env
                    .into_iter()
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                    .collect(),
                umask: None,
                keep_color: vec![],
                account_key: String::new(),
            };
            let account = &strategy["accounts"][name];
            assert_eq!(account_key(&ctx, account, &executor), want, "{name}");
        }
    }
}
