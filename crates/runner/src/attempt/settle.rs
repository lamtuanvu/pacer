//! The outcome of an attempt (R40, R41, R43, R43b): verification, the attempt record and its
//! usage row in one transaction, limit and broken marks, the fallback requeue and the result.
use super::{Inner, prepare::Ready, store, track::Seen, usage};
use pacer_exec::{
    broken::{broken_reason, mark_broken},
    driver::TurnStatus,
    limits::{detect_limit, exhaust_until},
    verify::verify_repo,
};
use pacer_foundation::Ctx;
use pacer_routing::runner::resolve_runner;
use serde_json::{Value, json};
use std::{collections::HashMap, time::Duration};

/// DROP5-style bound: a task is tried on at most this many executors.
const MAX_ATTEMPTS: usize = 3;

fn tail(s: &str, n: usize) -> &str {
    let mut start = s.len().saturating_sub(n);
    while !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

fn changed(files: &str) -> bool {
    let f = files.trim();
    !f.is_empty() && f != "(no changes)" && f != "(not a git repository)"
}

fn last_line_asks(text: &str) -> bool {
    text.trim().lines().last().is_some_and(|l| l.trim_end().ends_with('?'))
}

pub(super) fn settle(
    inner: &Inner,
    ctx: &Ctx,
    task: &Value,
    r: &Ready,
    seen: Seen,
    code: i32,
    failure: Option<&str>,
) {
    let now = pacer_foundation::ctx::unix_now();
    let stderr = std::fs::read_to_string(r.dir.join("stderr")).unwrap_or_default();
    let output = seen.final_text.clone().unwrap_or_default();
    let completed = matches!(seen.ended, Some(TurnStatus::Completed));
    let tokens = usage::fold(&r.driver, usage::extractor_of(&r.driver), &seen.events);
    let handshake = failure.is_some_and(|f| f.contains("handshake_failed"));
    let limit = seen.limit_category.is_some()
        || detect_limit(&r.agent, code, seen.timed_out, &stderr, &output);
    let broken = if limit {
        None
    } else if handshake {
        Some(format!("handshake failed: {}", tail(stderr.trim(), 200)))
    } else {
        broken_reason(code, seen.timed_out, &stderr, now - r.started_at, None)
    };
    let ok = completed && !seen.timed_out && !limit;
    let env: HashMap<String, String> = ctx.env.clone();
    let accept = task["brief"]["acceptance"].as_str().filter(|_| ok && broken.is_none());
    let verification = verify_repo(
        &r.workdir.to_string_lossy(),
        accept,
        &env,
        Duration::from_secs_f64(task["acceptanceTimeoutMin"].as_f64().unwrap_or(10.0) * 60.0),
        task["pipefail"].as_bool().unwrap_or(false),
    );
    let files_changed = changed(&verification.files);
    let acceptance_failed = verification.acceptance.as_ref().is_some_and(|a| !a.passed);
    let review = files_changed && !seen.timed_out && code > 0 && code < 126;
    let current = store::read(&inner.home, &r.id).unwrap_or_else(|| task.clone());
    let stop_pending = current.get("stopPending").is_some_and(|v| !v.is_null());
    let mut attempts = current["attempts"].as_array().cloned().unwrap_or_default();
    let mut record = json!({
        "executor": r.executor, "model": r.model, "actualModel": seen.model.clone().or(r.model.clone()),
        "startedAt": r.started_at, "endedAt": now, "exitCode": code, "timedOut": seen.timed_out,
        "limitHit": limit, "log": r.dir.join("stderr").to_string_lossy(),
        "usageAtStart": current["pendingAttempt"]["usageAtStart"],
        "tokens": usage::tokens_json(&tokens, now),
    });
    if let Some(reason) = &broken {
        record["brokenReason"] = json!(reason);
    }
    attempts.push(record.clone());
    let tried: Vec<String> = attempts
        .iter()
        .filter_map(|a| a["executor"].as_str().map(str::to_owned))
        .collect();
    // Marks come first: the drain's exclusions read them.
    if limit {
        let until = exhaust_until(&[], 3600, now as i64, &format!("{stderr}\n{output}")) as f64;
        let _ = pacer_engine::exhausted::mark_exhausted(ctx, &r.account_key(), until, false);
    }
    if let Some(reason) = &broken {
        let _ = mark_broken(&inner.home, &r.account_key(), reason, now as i64);
    }
    let strategy = inner.host.strategy().unwrap_or(Value::Null);
    let remaining: Vec<String> = strategy["runners"]
        .as_object()
        .map(|m| m.keys().cloned().collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .filter(|id| {
            !tried.contains(id)
                && resolve_runner(&strategy, id).is_some()
                && inner.host.executor_exclusion(ctx, &strategy, id).is_none()
        })
        .collect();
    let retry = (limit || broken.is_some()) && !stop_pending && tried.len() < MAX_ATTEMPTS && !remaining.is_empty();
    let asks = !ok && false;
    let _ = asks;
    let question = completed
        && !seen.timed_out
        && !files_changed
        && (r.driver == pacer_agents::acp::DRIVER_ID || r.driver == pacer_agents::codex::DRIVER_ID)
        && last_line_asks(&output);
    let tokens_for_row = tokens.clone();
    let usage_record = record.clone();
    let attempt = r.attempt;
    let account = r.account.clone();
    let write = |t: &mut Value| {
        t["attempts"] = json!(attempts);
        t["executorExitReceipt"] = json!({"attempt": attempt, "providerId": "pacer-exec-direct",
            "dir": r.dir.to_string_lossy(), "startedAt": r.started_at, "exitCode": code});
        if let Some(m) = t.as_object_mut() {
            for k in ["pendingAttempt", "attemptStartedAt", "question", "runnerPid", "startIntent"] {
                m.remove(k);
            }
        }
        if retry {
            t["state"] = json!("queued");
            t["queue"] = json!({"reason": "no_slot", "since": now});
            if let Some(m) = t.as_object_mut() {
                m.remove("executor");
                m.remove("run");
            }
            return;
        }
        if question {
            t["question"] = json!({"text": output, "at": now});
            t["run"]["state"] = json!("ended");
            return;
        }
        let status = if stop_pending {
            "stopped"
        } else if limit {
            "limit"
        } else if broken.is_some() {
            "failed"
        } else if !ok {
            if review { "partial" } else { "failed" }
        } else if acceptance_failed {
            "partial"
        } else {
            "done"
        };
        let mut report = if output.is_empty() { tail(&stderr, 2000).to_owned() } else { output.clone() };
        if status == "limit" {
            report = format!("every executor tried hit a limit ({})", tried.join(", "));
            if tried.len() >= MAX_ATTEMPTS {
                report = format!("attempt limit reached ({MAX_ATTEMPTS}); {report}");
            }
        } else if let Some(reason) = &broken {
            report = format!("executor not working: {reason}");
        } else if seen.timed_out {
            report = format!("timed out after {} min\n{report}", (r.timeout_s / 60.0).round());
        }
        let note = t["runNote"].as_str().unwrap_or("").to_owned();
        let why = t["placement"]["why"].as_str().unwrap_or("").to_owned();
        let head = if r.mode == pacer_repos::Mode::New {
            format!("ran in new worktree {} ({why})\n\n", r.workdir.display())
        } else {
            format!("ran in current worktree ({why})\n\n")
        };
        t["result"] = json!({
            "status": status, "executor": r.executor, "model": r.model,
            "files": verification.files,
            "acceptance": verification.to_json()["acceptance"],
            "report": format!("{head}{note}{report}"), "backend": "direct",
            "worktree": r.workdir.to_string_lossy(), "code": code,
        });
        t["state"] = json!(status);
        if let Some(m) = t.as_object_mut() {
            for k in ["run", "executor", "runnerPid", "queue"] {
                m.remove(k);
            }
        }
    };
    let result = store::settle_write(&inner.home, &r.id, now, write, |db, task| {
        usage::upsert(db, task, attempt, &usage_record, &tokens_for_row, Some(&account), now)
            .map_err(|e| pacer_store::StoreError::Admission(e.to_string()))
    });
    if let Err(e) = result {
        let _ = pacer_store::append_activity(
            ctx,
            json!({"type": "attempt_settle_failed", "task": r.id, "text": e}),
        );
    }
    let _ = std::fs::write(r.dir.join("report.md"), output);
}

/// A launch that could not start: the attempt is recorded with its exit and the task settles
/// `failed` (a missing CLI is exit 127 and marks the executor broken).
pub(super) fn refuse(inner: &Inner, ctx: &Ctx, task: &Value, refusal: &super::prepare::Refusal) {
    let now = pacer_foundation::ctx::unix_now();
    let id = task["id"].as_str().unwrap_or("");
    if refusal.code == 127 {
        let _ = mark_broken(&inner.home, &refusal.executor, &refusal.text, now as i64);
    }
    let _ = ctx;
    let record = json!({"executor": refusal.executor, "model": refusal.model, "startedAt": refusal.started_at,
        "endedAt": now, "exitCode": refusal.code, "timedOut": false, "limitHit": false,
        "log": "", "tokens": usage::tokens_json(&usage::Tokens::default(), now)});
    let text = refusal.text.clone();
    let executor = refusal.executor.clone();
    let model = refusal.model.clone();
    let code = refusal.code;
    store::update(&inner.home, id, now, |t| {
        let mut attempts = t["attempts"].as_array().cloned().unwrap_or_default();
        attempts.push(record);
        t["attempts"] = json!(attempts);
        t["result"] = json!({"status": "failed", "executor": executor, "model": model,
            "files": "(no changes)", "report": text, "backend": "direct", "code": code});
        t["state"] = json!("failed");
        if let Some(m) = t.as_object_mut() {
            for k in ["run", "executor", "runnerPid", "queue", "pendingAttempt", "attemptStartedAt", "startIntent"] {
                m.remove(k);
            }
        }
    });
}
