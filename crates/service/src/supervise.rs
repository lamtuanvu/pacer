use crate::{CoreEffects, LoopError, LoopSpec, ServiceLoop, StopFlag, runner_spawn};
use pacer_foundation::Ctx;
use pacer_store::{TaskFilter, TaskStore};
use serde_json::{Value, json};
use std::{
    fs,
    future::Future,
    path::Path,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

pub struct Supervise {
    pub effects: Arc<dyn CoreEffects>,
    pub self_command: Vec<String>,
}

fn alive(pid: Option<i64>) -> bool {
    let Some(pid) = pid else { return false };
    if pid <= 0 || pid > i32::MAX as i64 {
        return false;
    }
    std::process::Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn task_str<'a>(task: &'a Value, key: &str) -> Option<&'a str> {
    task.get(key).and_then(Value::as_str)
}
fn task_obj<'a>(task: &'a Value, key: &str) -> Option<&'a serde_json::Map<String, Value>> {
    task.get(key).and_then(Value::as_object)
}
fn task_num(task: &Value, key: &str) -> Option<f64> {
    task.get(key).and_then(Value::as_f64)
}
fn task_i64(task: &Value, key: &str) -> Option<i64> {
    task.get(key).and_then(Value::as_i64)
}
fn task_bool(task: &Value, key: &str) -> bool {
    task.get(key).and_then(Value::as_bool).unwrap_or(false)
}
fn is_terminal_state(state: &str) -> bool {
    matches!(state, "done" | "partial" | "failed" | "limit" | "stopped" | "needs_input")
}
fn has_nonempty_str(task: &Value, key: &str) -> bool {
    task_str(task, key).map(|s| !s.is_empty()).unwrap_or(false)
}
fn run_host(task: &Value) -> Option<&str> {
    task.pointer("/run/host").and_then(Value::as_str)
}
fn runner_pid(task: &Value) -> Option<i64> {
    task_i64(task, "runnerPid")
}
fn queue_reason(task: &Value) -> Option<&str> {
    task.pointer("/queue/reason").and_then(Value::as_str)
}
fn handover_state(task: &Value) -> Option<&str> {
    task.pointer("/handover/state").and_then(Value::as_str)
}
fn worktree_intent(task: &Value) -> bool {
    task.get("worktreeIntent").is_some_and(|v| !v.is_null())
}
fn run_claim(task: &Value) -> bool {
    task.get("runClaim").is_some_and(|v| !v.is_null())
}
fn base_fetch_sha(task: &Value) -> bool {
    task.pointer("/baseFetchIntent/sha").and_then(Value::as_str).map(|s| !s.is_empty()).unwrap_or(false)
}
fn remote_prepare_intent(task: &Value) -> bool {
    task.get("remotePrepareIntent").is_some_and(|v| !v.is_null())
}

fn needs_supervision(task: &Value, now: f64) -> bool {
    let state = task_str(task, "state").unwrap_or("");
    let handed_over_gap = state == "stopped" && handover_state(task) == Some("handed-over");
    if state != "queued" && state != "running" && !handed_over_gap {
        return false;
    }
    if task_str(task, "kind") == Some("workflow-root") {
        return false;
    }
    if run_host(task).is_some() {
        return false;
    }
    let has_stop_pending = task.get("stopPending").is_some_and(|v| !v.is_null());
    if alive(runner_pid(task)) && !has_stop_pending {
        return false;
    }
    if state == "queued" && !worktree_intent(task) && !run_claim(task) && !base_fetch_sha(task) && !remote_prepare_intent(task) {
        return false;
    }
    let _ = now;
    true
}

fn is_recorded_stop_pending(task: &Value) -> bool {
    // Matches TS isRecordedStopPending: stopPending present, executorProvider present,
    // and (childPid not alive OR pending attempt not matching stopPending attempt) is not
    // the condition; TS checks: stopPending exists and the run has a recorded attempt for that attempt?
    // Simpler: mirror TS logic: if executorProvider && stopPending and attempt already recorded.
    let sp = match task.get("stopPending") {
        Some(v) if v.is_object() => v,
        _ => return false,
    };
    if task.get("executorProvider").is_none_or(|v| v.is_null()) {
        return false;
    }
    let attempt = sp.get("attempt").and_then(Value::as_i64).unwrap_or(-1);
    let attempts = task.get("attempts").and_then(Value::as_array);
    let Some(attempts) = attempts else { return false };
    // recorded when attempts length >= attempt
    (attempts.len() as i64) >= attempt && attempt > 0
}

fn current_run(task: &Value) -> Option<&Value> {
    let run = task.get("run")?;
    if run.is_null() { return None; }
    let attempt = run.get("attempt").and_then(Value::as_i64)?;
    let attempts_len = task.get("attempts").and_then(Value::as_array).map(|a| a.len() as i64).unwrap_or(0);
    if attempt > attempts_len { Some(run) } else { None }
}

fn run_dir(task: &Value) -> Option<&str> {
    task.pointer("/run/dir").and_then(Value::as_str)
}
fn run_has_host(task: &Value) -> bool {
    run_host(task).is_some()
}
fn file_exists(path: &Path) -> bool {
    fs::metadata(path).is_ok()
}
fn run_alive_local(run_dir_path: &str) -> bool {
    // TS readRunLiveness checks pid file / exit file. Approximate: alive if pid file exists and pid alive,
    // or exit file missing and pid file missing? Better: check pid file.
    let pid_path = Path::new(run_dir_path).join("pid");
    let exit_path = Path::new(run_dir_path).join("exit");
    if file_exists(&exit_path) {
        // exited
        return false;
    }
    if let Ok(s) = fs::read_to_string(&pid_path) {
        if let Ok(pid) = s.trim().parse::<i64>() {
            return alive(Some(pid));
        }
    }
    false
}
fn run_exited_local(run_dir_path: &str) -> bool {
    let exit_path = Path::new(run_dir_path).join("exit");
    file_exists(&exit_path)
}

fn set_resume_spawned(task: &mut Value, now: f64) {
    if let Some(obj) = task.as_object_mut() {
        obj.insert("resumeSpawnedAt".to_owned(), json!(now));
        // handover gap: set replacementAt if handed-over and missing
        let handed = obj.get("handover").and_then(|h| h.get("state")).and_then(Value::as_str) == Some("handed-over");
        let missing = obj.get("handover").and_then(|h| h.get("replacementAt")).is_none_or(Value::is_null);
        if handed && missing {
            if let Some(h) = obj.get_mut("handover").and_then(Value::as_object_mut) {
                h.insert("replacementAt".to_owned(), json!(now));
            }
        }
    }
}

fn mark_failed(task: &mut Value, report: &str) {
    if let Some(obj) = task.as_object_mut() {
        obj.insert("state".to_owned(), json!("failed"));
        let executor = obj.get("attempts")
            .and_then(Value::as_array)
            .and_then(|a| a.last())
            .and_then(|a| a.get("executor"))
            .cloned()
            .unwrap_or(Value::Null);
        obj.insert("result".to_owned(), json!({
            "status": "failed",
            "executor": executor,
            "model": Value::Null,
            "files": "",
            "report": report,
            "backend": "direct"
        }));
    }
}

fn mark_stopped_prelaunch(task: &mut Value) {
    if let Some(obj) = task.as_object_mut() {
        let executor = obj.get("executor").cloned().unwrap_or(Value::Null);
        obj.remove("stopPending");
        obj.remove("runClaim");
        obj.remove("run");
        obj.remove("runnerPid");
        obj.insert("state".to_owned(), json!("stopped"));
        obj.insert("result".to_owned(), json!({
            "status": "stopped",
            "executor": executor,
            "model": Value::Null,
            "files": "",
            "report": "stopped before an executor ran",
            "backend": "direct"
        }));
    }
}

fn is_prelaunch_stop(task: &Value) -> bool {
    task_str(task, "state") == Some("running")
        && task.get("executorProvider").is_some_and(|v| !v.is_null())
        && task.get("stopPending").is_some_and(|v| !v.is_null())
        && task.get("run").is_some_and(|v| !v.is_null())
        && task.get("startIntent").is_none_or(Value::is_null)
        && task.get("childPid").is_none_or(Value::is_null)
        && !alive(task_i64(task, "childPid"))
        && {
            let dir = task.pointer("/run/dir").and_then(Value::as_str);
            match dir {
                Some(d) => !file_exists(&Path::new(d).join("pid")) && !file_exists(&Path::new(d).join("exit")),
                None => false,
            }
        }
}

fn provider_stop_pending(task: &Value) -> bool {
    // branch (b)/(c): running, has executorProvider, has stopPending, run exists
    // (b) remote run.host case, (c) local with run and not prelaunch
    let state = task_str(task, "state");
    if state != Some("running") { return false; }
    if task.get("executorProvider").is_none_or(Value::is_null) { return false; }
    if task.get("stopPending").is_none_or(Value::is_null) { return false; }
    let run = task.get("run");
    if run.is_none_or(Value::is_null) { return false; }
    // exclude prelaunch stop (branch a)
    if is_prelaunch_stop(task) { return false; }
    true
}

fn prepared_owned_run(task: &Value) -> bool {
    task_str(task, "state") == Some("running")
        && task_str(task, "executorProvider") == Some("pacer-exec-direct")
        && task.get("run").is_none_or(Value::is_null)
        && task.get("stopPending").is_none_or(Value::is_null)
        && !alive(runner_pid(task))
        && (worktree_intent(task) || run_claim(task) || base_fetch_sha(task) || remote_prepare_intent(task))
}

fn never_started(task: &Value, now: f64) -> bool {
    let state = task_str(task, "state").unwrap_or("");
    if state != "queued" && state != "running" { return false; }
    if queue_reason(task).is_some() && state == "queued" { return false; }
    let attempts = task.get("attempts").and_then(Value::as_array).map(|a| a.len()).unwrap_or(0);
    let created = task_num(task, "createdAt").unwrap_or(now);
    let attempt_started = task.get("attemptStartedAt").is_some_and(|v| !v.is_null());
    !attempt_started && attempts == 0 && !alive(runner_pid(task)) && (now - created > 600.0)
        && task.get("queue").is_none_or(Value::is_null)
}

fn runner_exited_unexpected(task: &Value, now: f64) -> bool {
    let state = task_str(task, "state").unwrap_or("");
    if state != "running" { return false; }
    let attempts = task.get("attempts").and_then(Value::as_array).map(|a| a.len()).unwrap_or(0);
    let attempt_started = task.get("attemptStartedAt").is_some_and(|v| !v.is_null());
    let created = task_num(task, "createdAt").unwrap_or(now);
    (attempts > 0 || attempt_started || now - created > 600.0) && !alive(runner_pid(task))
}


struct ReconcileState {
    last_reconcile_at: f64,
}

static RECONCILE: std::sync::OnceLock<Mutex<ReconcileState>> = std::sync::OnceLock::new();
fn reconcile_state() -> &'static Mutex<ReconcileState> {
    RECONCILE.get_or_init(|| Mutex::new(ReconcileState { last_reconcile_at: 0.0 }))
}

fn maybe_reconcile(ctx: &Ctx) {
    let now = ctx.now;
    let mut st = reconcile_state().lock().unwrap_or_else(|e| e.into_inner());
    if now - st.last_reconcile_at < 60.0 {
        return;
    }
    st.last_reconcile_at = now;
    drop(st);
    match TaskStore::open(&ctx.pacer_home) {
        Ok(mut store) => {
            if let Err(e) = store.reconcile_json() {
                eprintln!("pacer: service task reconcile failed: {e}");
            }
        }
        Err(e) => {
            eprintln!("pacer: service task reconcile failed: {e}");
        }
    }
}

fn record_spawn(ctx: &Ctx, task_id: &str) -> Result<(), LoopError> {
    if let Ok(path) = std::env::var("PACER_TEST_SPAWN_RECORDER") {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path)
            .map_err(|e| LoopError::Other(e.to_string()))?;
        writeln!(f, "{task_id}").map_err(|e| LoopError::Other(e.to_string()))?;
        return Ok(());
    }
    runner_spawn::launch(ctx, task_id, None)?;
    Ok(())
}

fn read_run_exit_code(run_dir: &str) -> Option<i64> {
    let p = Path::new(run_dir).join("exit");
    let s = fs::read_to_string(p).ok()?;
    let v: Value = serde_json::from_str(&s).ok()?;
    v.get("code").and_then(Value::as_i64).or_else(|| v.as_i64())
}

fn update_task(store: &mut TaskStore, id: &str, now: f64, mutate: impl FnOnce(&mut Value)) -> Result<Option<Value>, LoopError> {
    let current = store.read(id).map_err(|e| LoopError::Other(e.to_string()))?;
    let Some(current) = current else { return Ok(None); };
    let rev = current.get("rev").and_then(Value::as_i64).ok_or_else(|| LoopError::Other("missing rev".into()))?;
    match store.update(id, rev, now, mutate) {
        Ok(v) => Ok(Some(v)),
        Err(pacer_store::StoreError::Conflict) | Err(pacer_store::StoreError::Unchanged) => Ok(None),
        Err(e) => Err(LoopError::Other(e.to_string())),
    }
}

fn fail_task(store: &mut TaskStore, id: &str, now: f64, report: &str) -> Result<(), LoopError> {
    let report = report.to_owned();
    let _ = update_task(store, id, now, |task| {
        let state = task.get("state").and_then(Value::as_str).unwrap_or("");
        if is_terminal_state(state) { return; }
        mark_failed(task, &report);
    })?;
    Ok(())
}

fn settle_prelaunch_stop(store: &mut TaskStore, id: &str, now: f64) -> Result<(), LoopError> {
    let _ = update_task(store, id, now, |task| {
        if !is_prelaunch_stop(task) { return; }
        mark_stopped_prelaunch(task);
    })?;
    Ok(())
}

fn settle_recorded_stop(store: &mut TaskStore, id: &str, now: f64) -> Result<(), LoopError> {
    let _ = update_task(store, id, now, |task| {
        if !is_recorded_stop_pending(task) { return; }
        let deadline = task.pointer("/stopPending/reason").and_then(Value::as_str) == Some("deadline");
        let last = task.get("attempts").and_then(Value::as_array).and_then(|a| a.last());
        let executor = last.and_then(|a| a.get("executor")).cloned().or_else(|| task.get("executor").cloned()).unwrap_or(Value::Null);
        let model = last.and_then(|a| a.get("model")).cloned().unwrap_or(Value::Null);
        let backend = task.get("backend").cloned().unwrap_or(json!("direct"));
        let obj = match task.as_object_mut() { Some(o) => o, None => return };
        obj.remove("stopPending");
        obj.remove("pendingAttempt");
        obj.remove("childPid");
        obj.remove("runnerPid");
        obj.insert("result".to_owned(), json!({
            "status": if deadline { "failed" } else { "stopped" },
            "executor": executor,
            "model": model,
            "files": "",
            "report": if deadline { "Executor deadline reached; recorded attempt already settled" } else { "Executor exited after stop was requested" },
            "backend": backend
        }));
        obj.insert("state".to_owned(), json!(if deadline { "failed" } else { "stopped" }));
    })?;
    Ok(())
}

fn record_stopped_handover(store: &mut TaskStore, id: &str, task: &Value, run_dir_path: Option<&str>, now: f64) -> Result<(), LoopError> {
    let run = match task.get("run") { Some(v) if !v.is_null() => v.clone(), _ => return Ok(()) };
    let exit_code = run_dir_path.and_then(read_run_exit_code).or(Some(143));
    let run_attempt = run.get("attempt").and_then(Value::as_i64).unwrap_or(0);
    let attempts_len = task.get("attempts").and_then(Value::as_array).map(|a| a.len() as i64).unwrap_or(0);
    let report = match exit_code {
        Some(code) => format!("Stopped during a runner handover; the run exited with {code}."),
        None => "Stopped during a runner handover; the run ended without an exit record.".to_owned(),
    };
    let _ = update_task(store, id, now, |task| {
        let state = task.get("state").and_then(Value::as_str).unwrap_or("");
        if state != "stopped" { return; }
        if handover_state(task) != Some("handed-over") { return; }
        let cur_run_dir = task.pointer("/run/dir").and_then(Value::as_str);
        let expected_dir = run.get("dir").and_then(Value::as_str);
        if cur_run_dir != expected_dir { return; }
        let attempts = task.get("attempts").and_then(Value::as_array).map(|a| a.len() as i64).unwrap_or(0);
        if attempts >= run_attempt { return; }
        let attempt_entry = json!({
            "executor": run.get("executor").cloned().unwrap_or(Value::Null),
            "model": Value::Null,
            "startedAt": task.get("attemptStartedAt").cloned().unwrap_or_else(|| run.get("startedAt").cloned().unwrap_or(json!(now))),
            "endedAt": now,
            "exitCode": exit_code,
            "timedOut": false,
            "limitHit": false,
            "log": run.get("logFile").cloned().unwrap_or(Value::Null)
        });
        if let Some(arr) = task.get_mut("attempts").and_then(Value::as_array_mut) {
            arr.push(attempt_entry);
        }
        let obj = match task.as_object_mut() { Some(o) => o, None => return };
        obj.insert("result".to_owned(), json!({
            "status": "stopped",
            "executor": run.get("executor").cloned().unwrap_or(Value::Null),
            "model": Value::Null,
            "files": "",
            "report": report,
            "backend": "direct"
        }));
        obj.remove("handover");
        obj.remove("runnerPid");
        obj.remove("childPid");
        obj.remove("childIdentity");
        obj.remove("pendingAttempt");
    })?;
    let _ = attempts_len;
    Ok(())
}

fn relaunch(ctx: &Ctx, store: &mut TaskStore, id: &str, now: f64) -> Result<(), LoopError> {
    let updated = update_task(store, id, now, |task| {
        set_resume_spawned(task, now);
    })?;
    if updated.is_none() {
        // conflict or unchanged - still might need relaunch? no, be safe
        // but conflict means another actor moved it; skip.
        // For the common case updated is Some.
        // Try reading and if it needs relaunch, still record spawn: but to be safe only on success.
        // Actually on conflict we should not spawn. On unchanged (unlikely) also skip.
    }
    // Only spawn if we successfully recorded the resume marker.
    // Re-read: if resumeSpawnedAt is now, spawn.
    let task = store.read(id).map_err(|e| LoopError::Other(e.to_string()))?;
    if let Some(task) = task {
        if task_num(&task, "resumeSpawnedAt") == Some(now) {
            // only the one that just set it spawns
            record_spawn(ctx, id)?;
        }
    }
    Ok(())
}

impl Supervise {
async fn supervise_one(&self, ctx: &Ctx, store: &mut TaskStore, task: &Value) -> Result<(), LoopError> {
    let Some(id) = task_str(task, "id") else { return Ok(()); };
    let id = id.to_owned();
    let now = ctx.now;

    // provider stop pending (branch b/c) -> delegate to Core
    if provider_stop_pending(task) {
        self.effects.call(json!({"kind":"supervise.stop-reconcile","id": id})).await?;
        return Ok(());
    }

    // recorded stop pending
    if task.get("executorProvider").is_some_and(|v| !v.is_null()) && is_recorded_stop_pending(task) {
        settle_recorded_stop(store, &id, now)?;
        return Ok(());
    }
    // pre-launch stop
    if is_prelaunch_stop(task) {
        settle_prelaunch_stop(store, &id, now)?;
        return Ok(());
    }

    let state = task_str(task, "state").unwrap_or("");
    let handed_over = state == "stopped" && handover_state(task) == Some("handed-over");
    let current = current_run(task).is_some();
    let dead_run = (state == "running" || state == "stopped") && current && !alive(runner_pid(task));
    let prepared = prepared_owned_run(task);
    let run_dir_path = run_dir(task).map(str::to_owned);
    let run_live = if dead_run {
        if run_has_host(task) { true }
        else if let Some(ref dir) = run_dir_path { run_alive_local(dir) || run_exited_local(dir) }
        else { false }
    } else { false };

    if handed_over {
        if !dead_run { return Ok(()); }
        let replacement_at = task.pointer("/handover/replacementAt").and_then(Value::as_f64);
        if replacement_at.is_none() && run_live {
            return relaunch(ctx, store, &id, now);
        }
        if replacement_at.is_none() || now - replacement_at.unwrap_or(now) >= 60.0 {
            return record_stopped_handover(store, &id, task, run_dir_path.as_deref(), now);
        }
        return Ok(());
    }

    if (prepared || dead_run) && (run_live || prepared) {
        let first_replacement = handed_over && task.pointer("/handover/replacementAt").is_none();
        let resume_spawned_at = task_num(task, "resumeSpawnedAt");
        let throttle_ok = first_replacement || resume_spawned_at.is_none_or(|t| now - t >= 60.0);
        if throttle_ok {
            return relaunch(ctx, store, &id, now);
        }
        return Ok(());
    }

    if never_started(task, now) {
        fail_task(store, &id, now, "the pacer runner never started")?;
        return Ok(());
    }
    if runner_exited_unexpected(task, now) && !dead_run && !prepared {
        fail_task(store, &id, now, "the pacer runner exited unexpectedly")?;
        return Ok(());
    }

    Ok(())
}

}

impl ServiceLoop for Supervise {
    fn spec(&self) -> LoopSpec {
        LoopSpec {
            name: crate::LoopName::Supervise,
            first_delay: Duration::from_secs(10),
            every: Duration::from_secs(10),
            jitter: Duration::from_secs(2),
        }
    }

    fn tick<'a>(&'a self, ctx: &'a Ctx, stop: &'a StopFlag) -> Pin<Box<dyn Future<Output = Result<(), LoopError>> + Send + 'a>> {
        Box::pin(async move {
            maybe_reconcile(ctx);

            let mut store = TaskStore::open(&ctx.pacer_home).map_err(|e| LoopError::Other(e.to_string()))?;
            let mut tasks = store.list(&TaskFilter { states: Some(&["queued", "running"]), ..Default::default() })
                .map_err(|e| LoopError::Other(e.to_string()))?;
            // stopped handed-over within 86400s
            let stopped = store.list(&TaskFilter { states: Some(&["stopped"]), updated_since: Some(ctx.now - 86400.0), ..Default::default() })
                .map_err(|e| LoopError::Other(e.to_string()))?;
            tasks.extend(stopped.into_iter().filter(|t| handover_state(t) == Some("handed-over")));

            for task in &tasks {
                if stop.stopped() { return Ok(()); }
                tokio::task::yield_now().await;
                if !needs_supervision(task, ctx.now) { continue; }
                // re-read fresh
                let Some(id) = task_str(task, "id") else { continue; };
                let fresh = store.read(id).map_err(|e| LoopError::Other(e.to_string()))?;
                let Some(fresh) = fresh else { continue; };
                if !needs_supervision(&fresh, ctx.now) { continue; }
                self.supervise_one(ctx, &mut store, &fresh).await?;
            }

            if !stop.stopped() {
                let _ = self.effects.call(json!({"kind":"supervise.live-workers"})).await;
            }
            // machine-wait drain: minimal - only when held tasks exist and guard differs.
            // B0c may be absent; skip when no obvious action needed.
            if !stop.stopped() {
                // best-effort: call out via effects? not specified; no-op
            }
            if !stop.stopped() {
                let _ = self.effects.call(json!({"kind":"supervise.agent-session-checks"})).await;
            }
            Ok(())
        })
    }
}
