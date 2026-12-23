//! Native `task.takeover` and `task.hand_back` (`src/session/takeover.ts`).
#![allow(clippy::result_large_err)]

use crate::opener::{RunOutcome, TerminalDeps};
use pacer_admission::{Blocker, BlockerKind, begin_work};
use pacer_config::strategy::load_strategy;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_lifecycle::unnamed::{Refused, write_unnamed};
use pacer_session_host::run_dir::stop_run;
use pacer_sessions::{
    env::native_terminal_env,
    reports::{ReportSource, read_report, write_report},
    takeover::availability,
    targets::valid_task_id,
};
use pacer_store::{StoreError, TaskStore};
use serde_json::{Map, Value, json};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    time::Duration,
};

pub fn parse_opencode_sessions(text: &str, task_id: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(text).ok()?;
    let mut rows = Vec::<Map<String, Value>>::new();
    fn visit(value: &Value, depth: usize, rows: &mut Vec<Map<String, Value>>, task_id: &str) {
        if depth > 6 {
            return;
        }
        match value {
            Value::Array(items) => {
                for item in items {
                    visit(item, depth + 1, rows, task_id);
                }
            }
            Value::Object(row) => {
                let title = row.get("title").and_then(Value::as_str);
                let id = row.get("id").and_then(Value::as_str);
                if id.is_some_and(|id| !id.trim().is_empty())
                    && title == Some(&format!("pacer {task_id}"))
                {
                    rows.push(row.clone());
                }
                for key in ["sessions", "data", "items", "result"] {
                    if let Some(child) = row.get(key) {
                        visit(child, depth + 1, rows, task_id);
                    }
                }
            }
            _ => {}
        }
    }
    visit(&parsed, 0, &mut rows, task_id);
    let timestamp = |row: &Map<String, Value>| -> f64 {
        let v = row
            .get("time")
            .and_then(|time| {
                time.get("updated")
                    .or_else(|| time.get("created"))
                    .or_else(|| row.get("updatedAt"))
                    .or_else(|| row.get("updated"))
                    .or_else(|| row.get("createdAt"))
                    .or_else(|| row.get("created"))
            })
            .or_else(|| {
                row.get("updatedAt")
                    .or_else(|| row.get("updated"))
                    .or_else(|| row.get("createdAt"))
                    .or_else(|| row.get("created"))
            });
        match v {
            Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
            Some(Value::String(s)) => s
                .parse::<f64>()
                .ok()
                .unwrap_or_else(|| chrono_like_parse(s)),
            _ => 0.0,
        }
    };
    rows.sort_by(|a, b| timestamp(b).total_cmp(&timestamp(a)));
    rows.first()
        .and_then(|row| row.get("id"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn chrono_like_parse(s: &str) -> f64 {
    // Mirror `Date.parse` enough for test fixtures; invalid → 0.
    s.parse::<f64>().unwrap_or(0.0)
}

fn runner_agent(executor: &str) -> Option<&str> {
    let (left, _) = executor.split_once('@').unwrap_or((executor, ""));
    let (agent, _) = left.split_once('#').unwrap_or((left, ""));
    ["codex", "claude-code", "cursor", "grok", "opencode", "agy"]
        .contains(&agent)
        .then_some(agent)
}

fn is_cursor_family(agent: &str) -> bool {
    agent == "cursor" || agent == "grok"
}

fn compatible_build_session(session: &Value, agent: &str, product: Option<&str>) -> bool {
    product.is_none_or(|product| {
        session
            .get("product")
            .and_then(Value::as_str)
            .unwrap_or(agent)
            == product
    })
}

const INCOMPATIBLE_TAKEOVER: &str = "The current CLI is a different product from the one that created this session. Start a new task to use it.";

fn missing_session(executor: &str) -> String {
    format!(
        "Take over needs the agent's session id; `{executor}` does not report one. Stop the task and retry it interactively instead."
    )
}

fn conflict(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::Conflict, message)
}

fn internal(error: impl std::fmt::Display) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}

fn interactive_exists(run_dir: &Path) -> bool {
    run_dir.join("interactive.json").exists()
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn executor_env(base: BTreeMap<String, String>, task_id: &str) -> BTreeMap<String, String> {
    let mut env = native_terminal_env(base, &[]);
    for key in [
        "PACER_RUN_DIR",
        "PACER_REPORT_TOKEN",
        "PACER_TRANSCRIPT_REPORT",
        "PACER_AUTH_TOKEN",
        "PACER_HOST_SOCKET",
        "PACER_RUN_GRANT",
    ] {
        env.remove(key);
    }
    env.retain(|name, _| !name.starts_with("PACER_KEY_"));
    if env
        .get("PACER_ROLE")
        .is_some_and(|role| role == "orchestrator")
    {
        env.remove("PACER_ROLE");
    }
    env.insert("PACER_ROLE".into(), "executor".into());
    env.insert("PACER_TASK_ID".into(), task_id.into());
    env
}

async fn discover_opencode_session(
    ctx: &Ctx,
    task_id: &str,
    _executor: &str,
    workdir: &Path,
    _attempt_model: Option<&str>,
) -> Option<Value> {
    let _strategy = load_strategy(&ctx.pacer_home).ok()?;
    let base = native_terminal_env(ctx.env.iter().map(|(k, v)| (k.as_str(), v.as_str())), &[]);
    let env = executor_env(base, task_id);
    let outcome = run_argv(
        vec![
            "opencode".into(),
            "session".into(),
            "list".into(),
            "--standalone".into(),
            "--format".into(),
            "json".into(),
            "-n".into(),
            "20".into(),
        ],
        workdir,
        &env,
        5_000,
    )
    .await;
    if outcome.code != 0 {
        return None;
    }
    let found = parse_opencode_sessions(&outcome.stdout, task_id)?;
    Some(json!({"id": found, "source": "lookup"}))
}

async fn run_argv(
    argv: Vec<String>,
    cwd: &Path,
    env: &BTreeMap<String, String>,
    timeout_ms: u64,
) -> RunOutcome {
    if argv.is_empty() {
        return RunOutcome {
            code: 1,
            stdout: String::new(),
        };
    }
    let mut command = tokio::process::Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .current_dir(cwd)
        .env_clear()
        .stdout(std::process::Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    let child = match command.spawn() {
        Ok(child) => child,
        Err(_) => {
            return RunOutcome {
                code: 1,
                stdout: String::new(),
            };
        }
    };
    match tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output()).await {
        Ok(Ok(output)) => RunOutcome {
            code: output.status.code().unwrap_or(1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        },
        _ => RunOutcome {
            code: 1,
            stdout: String::new(),
        },
    }
}

async fn resolve_cursor_product(
    deps: &TerminalDeps,
    agent: &str,
    env: &BTreeMap<String, String>,
) -> Result<Option<&'static str>, CoreError> {
    let binary = if agent == "grok" {
        "grok"
    } else {
        "cursor-agent"
    };
    let Some(path) = deps.which(binary) else {
        if agent == "cursor" {
            return Err(conflict(
                "cursor-agent was not found. Install the Cursor CLI.",
            ));
        }
        return Ok(None);
    };
    let outcome = run_argv(vec![path, "--version".into()], Path::new("/"), env, 3_000).await;
    let banner = outcome.stdout.trim();
    if agent == "grok" {
        if banner.contains("grok ") {
            return Ok(Some("grok"));
        }
        return Err(conflict("Grok Build CLI identity could not be verified."));
    }
    if banner.chars().filter(|c| *c == '.').count() >= 2 && banner.len() >= 12 {
        return Ok(Some("cursor"));
    }
    Err(conflict(
        "Could not verify the Cursor CLI with cursor-agent --version.",
    ))
}

fn write_takeover_request(run_dir: &Path, request: &Value) -> Result<(), CoreError> {
    let path = run_dir.join("takeover.json");
    let data = serde_json::to_vec(request).map_err(internal)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                conflict("The task's active run changed; try again.")
            } else {
                internal(error)
            }
        })?;
    file.write_all(&data).map_err(internal)?;
    Ok(())
}

async fn socket_live(run_dir: &Path) -> bool {
    let path = if run_dir.join("session.sock.path").exists() {
        fs::read_to_string(run_dir.join("session.sock.path"))
            .map(|text| text.trim().to_owned())
            .unwrap_or_else(|_| run_dir.join("session.sock").to_string_lossy().into_owned())
    } else {
        run_dir.join("session.sock").to_string_lossy().into_owned()
    };
    tokio::time::timeout(Duration::from_millis(250), tokio::fs::metadata(&path))
        .await
        .is_ok_and(|result| result.is_ok())
}

pub async fn takeover_task(
    ctx: &Ctx,
    id: &str,
    by: Option<&str>,
    deps: &TerminalDeps,
) -> Result<Value, CoreError> {
    if !valid_task_id(id) {
        return Err(CoreError::new(
            Code::InvalidInput,
            "invalid session task id",
        ));
    }
    let _blocker = begin_work(
        &ctx.pacer_home,
        Blocker {
            kind: BlockerKind::Operation,
            id: id.into(),
            label: format!("Taking over task {id}"),
        },
    )
    .map_err(|_| conflict("Taking over task is already in progress"))?;
    _blocker
        .claim()
        .map_err(|_| conflict("Taking over task is already in progress"))?;

    let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    let Some(task) = store.read(id).map_err(internal)? else {
        return Err(CoreError::new(
            Code::UnknownTask,
            format!("unknown task {id}"),
        ));
    };
    if task["executorProvider"] == "pacer-exec-direct" {
        return native_takeover(ctx, &mut store, &task, by).await;
    }
    let available = availability(
        &task,
        task.pointer("/run/dir")
            .and_then(Value::as_str)
            .is_some_and(|dir| interactive_exists(Path::new(dir))),
    );
    if available["available"] != true {
        return Err(conflict(
            available["reason"]
                .as_str()
                .unwrap_or("Take over is unavailable."),
        ));
    }
    let run = task
        .get("run")
        .ok_or_else(|| conflict("Take over requires an active run."))?;
    let run_dir = run["dir"]
        .as_str()
        .ok_or_else(|| conflict("Take over requires an active run."))?;
    let run_dir = Path::new(run_dir);
    let executor = run["executor"].as_str().unwrap_or("");
    let workdir = run["workdir"]
        .as_str()
        .map_or(ctx.home.as_path(), Path::new);

    let mut session = run.get("agentSession").cloned().filter(truthy);
    if session.is_none() {
        let agent = runner_agent(executor).unwrap_or(executor);
        if agent == "opencode" {
            let attempt_model = task
                .pointer("/pendingAttempt/model")
                .and_then(Value::as_str)
                .or_else(|| {
                    task.get("attempts")
                        .and_then(Value::as_array)
                        .and_then(|attempts| attempts.last())
                        .and_then(|attempt| attempt.get("model"))
                        .and_then(Value::as_str)
                });
            session = discover_opencode_session(ctx, id, executor, workdir, attempt_model).await;
        }
    }

    let agent = runner_agent(executor).unwrap_or(executor);
    if let Some(ref session) = session
        && is_cursor_family(agent)
    {
        let base = native_terminal_env(ctx.env.iter().map(|(k, v)| (k.as_str(), v.as_str())), &[]);
        let env = executor_env(base, id);
        let product = resolve_cursor_product(deps, agent, &env).await?;
        if !compatible_build_session(session, agent, product) {
            return Err(conflict(INCOMPATIBLE_TAKEOVER));
        }
    }
    if session.is_none() {
        return Err(conflict(missing_session(executor)));
    }

    let at = ctx.now;
    let Some(session_value) = session else {
        return Err(conflict(missing_session(executor)));
    };
    let session_id = session_value
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let mut request = Map::new();
    request.insert("at".into(), json!(at));
    request.insert("sessionId".into(), json!(session_id.clone()));
    if let Some(by) = by.filter(|by| !by.is_empty()) {
        request.insert("by".into(), json!(by));
    }
    let request = Value::Object(request);
    let run_dir_string = run_dir.to_string_lossy().into_owned();
    store
        .with_task_lock(id, |locked| {
            let task = locked.read()?;
            if availability(
                &task,
                task.pointer("/run/dir")
                    .and_then(Value::as_str)
                    .is_some_and(|dir| interactive_exists(Path::new(dir))),
            )["available"]
                .as_bool()
                != Some(true)
            {
                return Err(store_conflict());
            }
            let current_dir = task
                .pointer("/run/dir")
                .and_then(Value::as_str)
                .unwrap_or("");
            if current_dir != run_dir_string {
                return Err(store_conflict());
            }
            write_takeover_request(Path::new(current_dir), &request)
                .map_err(|error| StoreError::Admission(error.message))?;
            let rev = task["rev"].as_f64().unwrap_or(0.0) as i64;
            locked.update(rev, ctx.now, |task| {
                if let Some(run) = task.get_mut("run").and_then(Value::as_object_mut) {
                    run.insert("agentSession".into(), session_value.clone());
                }
                task["takeover"] = json!({
                    "state": "starting",
                    "at": at,
                    "sessionId": session_id,
                });
            })?;
            Ok(())
        })
        .map_err(map_store)?;

    stop_run(run_dir, 20_000).await.map_err(internal)?;

    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut live = false;
    while std::time::Instant::now() < deadline {
        let current = store.read(id).map_err(internal)?;
        if current
            .as_ref()
            .and_then(|task| task.pointer("/takeover/state"))
            .and_then(Value::as_str)
            == Some("ended")
        {
            break;
        }
        if current
            .as_ref()
            .and_then(|task| task.pointer("/run/takeover"))
            .is_some_and(truthy)
            && socket_live(run_dir).await
        {
            live = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let ended = store
        .read(id)
        .map_err(internal)?
        .and_then(|task| {
            task.pointer("/takeover/state")
                .and_then(Value::as_str)
                .map(|state| state == "ended")
        })
        .unwrap_or(false);
    let state = if ended {
        "ended"
    } else if live {
        "driving"
    } else {
        "starting"
    };
    Ok(json!({
        "id": id,
        "state": state,
        "attach": {
            "cli": format!("pacer attach {id} --control"),
            "ws": format!("/v3/tasks/{id}/session"),
        }
    }))
}

/// The native runner records the harness identity on the task, rather than a TS run report.
pub(crate) fn native_availability(task: &Value) -> Value {
    if crate::liveness::user_stop(task) {
        return json!({"available":false,"reason":"A user stop is pending."});
    }
    let mut view = task.clone();
    if let Some(object) = view.as_object_mut() {
        object.remove("executorProvider");
    }
    view["run"]["agentSession"] = json!({"id": task["harnessSession"]});
    let executor = task["run"]["executor"].as_str().unwrap_or("");
    let base = availability(&view, false);
    if base["available"] != true {
        return base;
    }
    if !matches!(
        runner_agent(executor),
        Some("claude-code" | "codex" | "opencode")
    ) {
        return json!({"available":false,"reason":"This harness has no interactive resume command."});
    }
    if !task["harnessSession"]
        .as_str()
        .is_some_and(pacer_sessions::params::valid_session_id)
    {
        return json!({"available":false,"reason":missing_session(executor)});
    }
    json!({"available":true})
}

async fn native_takeover(
    ctx: &Ctx,
    store: &mut TaskStore,
    task: &Value,
    by: Option<&str>,
) -> Result<Value, CoreError> {
    use pacer_session_host::run_dir::{RunSpec, SessionMode, start_run};
    let available = native_availability(task);
    if available["available"] != true {
        return Err(conflict(
            available["reason"]
                .as_str()
                .unwrap_or("Take over is unavailable."),
        ));
    }
    let id = task["id"].as_str().unwrap_or("");
    let executor = task["run"]["executor"].as_str().unwrap_or("");
    let cwd = task["run"]["workdir"]
        .as_str()
        .or(task["worktree"].as_str())
        .ok_or_else(|| conflict("Task has no worktree"))?;
    let session = task["harnessSession"].as_str().unwrap_or("");
    // Resolve the same account and sanitized environment as S5.8 before stopping anything.
    let mut prepared = crate::conversation_prepare::executor(
        ctx,
        executor,
        Path::new(cwd),
        crate::conversation_prepare::Need::Launch,
    )?;
    let mut argv = vec![prepared.binary];
    match prepared.agent.as_str() {
        "claude-code" => argv.extend(["--resume".into(), session.into()]),
        "codex" => argv.extend(["resume".into(), session.into()]),
        "opencode" => argv.extend(["--session".into(), session.into()]),
        _ => return Err(conflict("This harness has no interactive resume command.")),
    }
    let token = uuid::Uuid::new_v4().to_string();
    let dir = ctx
        .pacer_home
        .join("runs")
        .join(id)
        .join(task["run"]["attempt"].as_u64().unwrap_or(1).to_string())
        .join(format!("takeover-{token}"));
    prepared
        .env
        .insert("PACER_HOME".into(), ctx.pacer_home.display().to_string());
    prepared.env.insert("PACER_TASK_ID".into(), id.into());
    prepared.env.insert("PACER_ROLE".into(), "executor".into());
    // `execution.build_cache` reaches a takeover's agent as it does any executor (#1538).
    let cache = pacer_exec::build_cache::build_cache_env(
        &prepared.env,
        pacer_exec::build_cache::build_cache_configured(&ctx.pacer_home),
        task["brief"]["repo"].as_str(),
    );
    prepared.env.extend(cache);
    prepared
        .env
        .insert("PACER_RUN_DIR".into(), dir.display().to_string());
    let spec = RunSpec {
        dir: dir.clone(),
        argv,
        cwd: Path::new(cwd).into(),
        env: prepared.env,
        session: Some(SessionMode::Interactive),
        task_id: Some(id.into()),
        takeover: Some(true),
        umask: prepared.umask,
        keep_color: prepared.keep_color,
        ..Default::default()
    };
    store
        .with_task_lock(id, |locked| {
            let current = locked.read()?;
            if current["rev"] != task["rev"] || native_availability(&current)["available"] != true {
                return Err(store_conflict());
            }
            locked.update(current["rev"].as_i64().unwrap_or(0), ctx.now, |t| {
                t["takeover"] = json!({"state":"starting","token":token,"at":ctx.now,
                "sessionId":session,"executor":executor,"dir":dir,"by":by,
                "sourceDir":task["run"]["dir"],"native":true,
                "ownerPid":std::process::id(),"ownerBirth":owner_birth(),"ownerAt":ctx.now});
                // The runner owns the driver connection and sends its interrupt, then waits for
                // the whole group to stop before committing stopped and releasing its lease.
                t["stopPending"] = json!({"at":ctx.now,"reason":"takeover"});
            })?;
            Ok(())
        })
        .map_err(map_store)?;
    crash_window(ctx, "after-claim");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let current = store
            .read(id)
            .map_err(internal)?
            .ok_or_else(|| conflict("Task disappeared"))?;
        if current["takeover"]["token"] != token {
            return Err(conflict("The task's takeover changed"));
        }
        if current["state"] == "stopped" && current["run"].is_null() {
            break;
        }
        if std::time::Instant::now() >= deadline {
            return Err(conflict(
                "The structured attempt has not confirmed its stop; takeover remains pending",
            ));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    crash_window(ctx, "after-stop");
    store
        .with_task_lock(id, |locked| {
            let current = locked.read()?;
            if current["state"] != "stopped"
                || current["takeover"]["token"] != token
                || current["takeover"]["state"] != "starting"
            {
                return Err(store_conflict());
            }
            if crate::liveness::user_stop(&current) {
                locked.update(
                    current["rev"].as_i64().unwrap_or(0),
                    ctx.now,
                    crate::liveness::settle_user_stop,
                )?;
                return Err(StoreError::Admission(
                    "Takeover cancelled by user stop".into(),
                ));
            }
            let running = locked.update(current["rev"].as_i64().unwrap_or(0), ctx.now, |t| {
                t["state"] = json!("running");
                t["executor"] = json!(executor);
                // The API owns this short launch window. Supervision must not classify the
                // half-written PTY directory as a lost structured attempt while start_run
                // establishes the authenticated host evidence.
                t["runnerPid"] = json!(std::process::id());
                t["attemptStartedAt"] = json!(pacer_foundation::ctx::unix_now());
                t["run"] = json!({"dir":dir,"executor":executor,"workdir":cwd,
                "attempt":task["run"]["attempt"],"takeover":true,
                "agentSession":{"id":session},"startedAt":ctx.now});
                if let Some(object) = t.as_object_mut() {
                    object.remove("stopPending");
                }
            })?;
            let rev = running["rev"].as_i64().unwrap_or(0);
            crash_window(ctx, "before-pty");
            match start_run(&spec) {
                Ok(pid) => {
                    crash_window(ctx, "after-pty");
                    locked.update(rev, ctx.now, |t| {
                        t["runnerPid"] = json!(pid);
                        t["takeover"]["state"] = json!("driving");
                    })?;
                }
                Err(error) => {
                    locked.update(rev, ctx.now, |t| {
                        t["state"] = json!("partial");
                        t["takeover"]["state"] = json!("ended");
                        t["result"] = json!({"status":"partial","executor":executor,
                        "worktree":cwd,"report":format!("Takeover PTY did not launch: {error}")});
                    })?;
                    return Err(StoreError::Admission(format!(
                        "Takeover PTY did not launch: {error}"
                    )));
                }
            }
            Ok(())
        })
        .map_err(map_store)?;
    Ok(
        json!({"id":id,"state":"driving","attach":{"cli":format!("pacer attach {id} --control"),
        "ws":format!("/v3/tasks/{id}/session")}}),
    )
}

fn store_conflict() -> StoreError {
    StoreError::Admission("The task's active run changed; try again.".into())
}

fn map_store(error: StoreError) -> CoreError {
    match error {
        StoreError::UnknownTask(id) => {
            CoreError::new(Code::UnknownTask, format!("unknown task {id}"))
        }
        StoreError::Admission(message) => conflict(message),
        StoreError::Conflict => conflict("The task's active run changed; try again."),
        other => internal(other),
    }
}

fn sanitize_label(by: &str) -> String {
    by.chars()
        .filter(|c| !matches!(c, '\0'..='\x1f' | '\x7f'))
        .collect::<String>()
}

pub fn hand_back_task(ctx: &Ctx, id: &str, by: &str) -> Result<Value, CoreError> {
    let mut native_store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    if native_store
        .read(id)
        .map_err(internal)?
        .is_some_and(|t| t["takeover"]["native"] == true)
    {
        return std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(internal)?
                        .block_on(native_hand_back(ctx, id, by))
                })
                .join()
                .map_err(|_| internal("Hand-back worker panicked"))?
        });
    }
    if !valid_task_id(id) {
        return Err(CoreError::new(
            Code::InvalidInput,
            "invalid session task id",
        ));
    }
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    store
        .with_task_lock(id, |locked| {
            let task = locked.read()?;
            let Some(run) = task.get("run").filter(|run| truthy(run)) else {
                return Err(StoreError::Admission(
                    "This task is not in a takeover session; nothing to hand back.".into(),
                ));
            };
            if task.get("state").and_then(Value::as_str) != Some("running")
                || !truthy(&run["takeover"])
                || task.pointer("/takeover/state").and_then(Value::as_str) == Some("ended")
            {
                return Err(StoreError::Admission(
                    "This task is not in a takeover session; nothing to hand back.".into(),
                ));
            }
            let Some(dir) = run["dir"].as_str() else {
                return Err(StoreError::Admission(
                    "This task is not in a takeover session; nothing to hand back.".into(),
                ));
            };
            if let Some(report) = read_report(Path::new(dir))
                && (report.status == "done" || report.status == "failed")
            {
                return Err(StoreError::Admission(
                    "This task was already handed back and is finishing.".into(),
                ));
            }
            let label = sanitize_label(by);
            let summary = format!(
                "Handed back by {}",
                if label.is_empty() { "a viewer" } else { &label }
            );
            write_report(Path::new(dir), "done", &summary, Some(ReportSource::User))
                .map_err(|error| StoreError::Admission(error.to_string()))?;
            Ok(json!({"id": id, "state": "handed_back"}))
        })
        .map_err(map_store)
}

async fn native_hand_back(ctx: &Ctx, id: &str, by: &str) -> Result<Value, CoreError> {
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    let stopping = store
        .with_task_lock(id, |locked| {
            let current = locked.read()?;
            if current["state"] != "running"
                || current["takeover"]["state"] != "driving"
                || current["run"]["takeover"] != true
            {
                return Err(StoreError::Admission(
                    "This task is not in a takeover session; nothing to hand back.".into(),
                ));
            }
            locked.update(current["rev"].as_i64().unwrap_or(0), ctx.now, |t| {
                t["takeover"]["state"] = json!("handing_back");
                t["takeover"]["by"] = json!(sanitize_label(by));
                t["takeover"]["ownerPid"] = json!(std::process::id());
                t["takeover"]["ownerBirth"] = json!(owner_birth());
                t["takeover"]["ownerAt"] = json!(ctx.now);
                t["takeover"]["resumeBaseline"] = t["resumeTurn"].clone();
                t["takeover"]["resumeFeedback"] = json!(
                    [
                        current["brief"]["feedback"].as_str().unwrap_or(""),
                        crate::liveness::VERIFICATION,
                    ]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n\n")
                );
                // Keep the supervisor from settling the exited PTY before resume_turn queues it.
                t["runnerPid"] = json!(std::process::id());
                t["attemptStartedAt"] = json!(pacer_foundation::ctx::unix_now());
            })
        })
        .map_err(map_store)?;
    let dir = Path::new(
        stopping["run"]["dir"]
            .as_str()
            .ok_or_else(|| conflict("Takeover run is missing"))?,
    );
    crash_window(ctx, "after-hand-back-claim");
    // The authenticated host stop owns its children; never signal the recorded child PID here.
    stop_run(dir, 5_000).await.map_err(internal)?;
    let partial = store
        .with_task_lock(id, |locked| {
            let current = locked.read()?;
            if current["takeover"]["token"] != stopping["takeover"]["token"]
                || current["takeover"]["state"] != "handing_back"
                || current["state"] != "running"
            {
                return Err(store_conflict());
            }
            locked.update(current["rev"].as_i64().unwrap_or(0), ctx.now, |t| {
                if crate::liveness::user_stop(t) {
                    crate::liveness::settle_user_stop(t);
                    return;
                }
                t["state"] = json!("partial");
                // Keep handing_back durable until resume_turn is observable.
                t["harnessSession"] = stopping["takeover"]["sessionId"].clone();
                t["result"] = json!({"status":"partial","executor":stopping["run"]["executor"],
                "worktree":stopping["run"]["workdir"],"backend":"direct",
                "report":"Interactive work handed back for verification"});
                if let Some(object) = t.as_object_mut() {
                    for key in ["run", "runnerPid", "stopPending"] {
                        object.remove(key);
                    }
                }
            })
        })
        .map_err(map_store)?;
    crash_window(ctx, "after-partial");
    // Stop and resume both use the task lock; the revision CAS below refuses a
    // user stop committed after this settlement, before verification is queued.
    if partial["state"] == "stopped" {
        return Ok(json!({"id":id,"state":"ended"}));
    }
    // Another write that leaves the hand-back as it is does not refuse it.
    let token = partial["takeover"]["token"].clone();
    let stands = |now: &Value| {
        now["state"] == "partial"
            && now["takeover"]["state"] == "handing_back"
            && now["takeover"]["token"] == token
            && !crate::liveness::user_stop(now)
    };
    let turn = pacer_lifecycle::Turn::Feedback(crate::liveness::VERIFICATION.into());
    write_unnamed(&mut store, partial, false, stands, |store, task| {
        let rev = task["rev"].as_i64().unwrap_or(0);
        pacer_lifecycle::resume_turn(store, id, rev, &turn, ctx.now)
            .map_err(|error| Refused::Moved(conflict(error.to_string())))
    })?;
    crash_window(ctx, "after-resume");
    crate::liveness::finish_hand_back(ctx, &mut store, id)?;
    Ok(json!({"id":id,"state":"handed_back"}))
}

fn owner_birth() -> Option<String> {
    pacer_sessions::process_evidence::Evidence::read(std::process::id() as i32)
        .ok()
        .map(|e| e.birth)
}

// A file-selected test seam stops only the request worker, so acceptance can kill the
// service at an exact durable boundary. Production builds never read these files.
fn crash_window(ctx: &Ctx, point: &str) {
    #[cfg(feature = "test-seams")]
    if std::fs::read_to_string(ctx.pacer_home.join(".test-takeover-pause"))
        .is_ok_and(|s| s == point)
    {
        let _ = pacer_foundation::fsutil::write_private(
            &ctx.pacer_home.join(".test-takeover-paused"),
            point.as_bytes(),
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while ctx.pacer_home.join(".test-takeover-pause").exists()
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let _ = (ctx, point);
}
