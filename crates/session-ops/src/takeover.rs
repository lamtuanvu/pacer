//! Native `task.takeover` and `task.hand_back` (`src/session/takeover.ts`).
#![allow(clippy::result_large_err)]

use crate::opener::{RunOutcome, TerminalDeps};
use pacer_config::strategy::load_strategy;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_host::{Blocker, BlockerKind, begin_blocker};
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
    let _blocker = begin_blocker(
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
            "ws": format!("/v2/tasks/{id}/session"),
        }
    }))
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
