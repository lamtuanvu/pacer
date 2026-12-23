//! The outcome of an attempt (R40, R41, R43, R43b): verification, the attempt record and its
//! usage row in one transaction, limit and broken marks, the fallback requeue and the result.
use super::{Inner, prepare::Ready, store, track::Seen, usage};
use pacer_exec::{
    broken::{broken_reason, mark_broken},
    driver::{AgentEvent, Dir, DriverState, JournalLine, TurnStatus},
    limits::{detect_limit, exhaust_until},
    verify::verify_repo,
};
use pacer_foundation::Ctx;
use serde_json::{Value, json};
use std::cell::RefCell;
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
    text.trim()
        .lines()
        .last()
        .is_some_and(|l| l.trim_end().ends_with('?'))
}

/// The wrapper's journal failure (`protocol_journal_full`, `protocol_journal_error`), as its
/// code and message. The exit frame carries the code; the message is in the `failure` file,
/// read as a regular file (never through a link), at most 4 KiB, and cut to 500 characters.
fn journal_failure(failure: Option<&str>, dir: &std::path::Path) -> Option<(String, String)> {
    use std::io::Read;
    let path = dir.join("failure");
    let file: Option<Value> = std::fs::symlink_metadata(&path)
        .ok()
        .filter(|m| m.is_file())
        .and_then(|_| std::fs::File::open(&path).ok())
        .and_then(|f| {
            let mut bytes = Vec::new();
            f.take(4096).read_to_end(&mut bytes).ok()?;
            serde_json::from_slice(&bytes).ok()
        });
    let code = failure
        .map(|f| {
            serde_json::from_str::<Value>(f)
                .ok()
                .and_then(|v| v["code"].as_str().map(str::to_owned))
                .unwrap_or_else(|| f.to_owned())
        })
        .or_else(|| {
            file.as_ref()
                .and_then(|v| v["code"].as_str().map(str::to_owned))
        })?;
    code.starts_with("protocol_journal").then(|| {
        let message = file.as_ref().and_then(|v| v["message"].as_str());
        (
            code,
            message.unwrap_or_default().chars().take(500).collect(),
        )
    })
}

/// The task's checks wait for an agent added to it (`agentChecksPending`). A store that cannot be
/// read counts as waiting: a missing result is checked again, a wrong one is believed.
fn checks_pending(inner: &Inner, id: &str) -> bool {
    pacer_lifecycle::AdmissionState::open(&inner.home)
        .ok()
        .and_then(|mut state| {
            let db = state.tasks.connection().ok()?;
            Some(pacer_store::owner::agent_checks_pending(db, id))
        })
        .unwrap_or(true)
}

/// How long the acceptance may run: the brief's `acceptance_timeout_min`, else ten minutes.
fn acceptance_limit(brief: &Value) -> Duration {
    Duration::from_secs_f64(brief["acceptanceTimeoutMin"].as_f64().unwrap_or(10.0) * 60.0)
}

/// Settles the attempt. Returns true once the outcome is committed; false leaves the task as
/// it is (the lease stays held) so nothing is freed while the record still says `running`.
pub(crate) fn settle(
    inner: &Inner,
    ctx: &Ctx,
    task: &Value,
    r: &Ready,
    seen: Seen,
    code: i32,
    failure: Option<&str>,
) -> bool {
    let now = pacer_foundation::ctx::unix_now();
    guard_failure(inner, r, now);
    let stderr = std::fs::read_to_string(r.dir.join("stderr")).unwrap_or_default();
    let output = seen.final_text.clone().unwrap_or_default();
    let completed = matches!(seen.ended, Some(TurnStatus::Completed));
    let failed_turn = matches!(seen.ended, Some(TurnStatus::Failed { .. }));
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
    let accept = task["brief"]["acceptance"]
        .as_str()
        .filter(|_| ok && broken.is_none());
    // The phase goes on the record first: from then on no agent is added to the task (it would work
    // in the checkout under test). One added before it has the acceptance run once it ends
    // (`pacer-agent-sessions`), so it is not run here.
    if accept.is_some() {
        super::track::write_phase(inner, r, "testing", None);
    }
    let accept = accept.filter(|_| !checks_pending(inner, &r.id));
    let verification = verify_repo(
        &r.workdir.to_string_lossy(),
        accept,
        &env,
        acceptance_limit(&task["brief"]),
        task["brief"]["pipefail"] == true,
    );
    let files_changed = changed(&verification.files);
    let acceptance_failed = verification.acceptance.as_ref().is_some_and(|a| !a.passed);
    // R41: changes with a failed turn, or a CLI that exited non-zero, are worth a review.
    let review = files_changed && !seen.timed_out && (failed_turn || (code > 0 && code < 126));
    let limit_report = limit.then(|| {
        if output.is_empty() {
            tail(stderr.trim(), 500).to_owned()
        } else {
            tail(output.trim(), 500).to_owned()
        }
    });
    // Marks come first: the drain's exclusions read them.
    if limit {
        let until = exhaust_until(&[], 3600, now as i64, &format!("{stderr}\n{output}")) as f64;
        let _ = pacer_engine::exhausted::mark_exhausted(ctx, &r.account_key(), until, false);
    }
    if let Some(reason) = &broken {
        let _ = mark_broken(&inner.home, &r.account_key(), reason, now as i64);
    }
    let question = completed
        && !seen.timed_out
        && !files_changed
        && (r.driver == pacer_agents::acp::DRIVER_ID || r.driver == pacer_agents::codex::DRIVER_ID)
        && last_line_asks(&output);
    let outcome = RefCell::new(String::new());
    let usage_record = RefCell::new(Value::Null);
    let (attempt, account) = (r.attempt, r.account.clone());
    let write = |t: &mut Value| {
        let stop_pending = t.get("stopPending").is_some_and(|v| !v.is_null());
        let mut record = json!({
            "executor": r.executor, "model": r.model,
            "harnessSession": seen.session,
            "actualModel": seen.model.clone().or_else(|| r.model.clone()),
            "startedAt": r.started_at, "endedAt": now, "exitCode": code, "timedOut": seen.timed_out,
            "limitHit": limit, "log": r.dir.join("stderr").to_string_lossy(),
            "usageAtStart": t["pendingAttempt"]["usageAtStart"],
            "tokens": usage::tokens_json(&tokens, now),
        });
        if !t["pendingAttempt"]["tier"].is_null() {
            record["tier"] = t["pendingAttempt"]["tier"].clone();
        }
        if let Some(reason) = &broken {
            record["brokenReason"] = json!(reason);
        }
        if let Some(report) = &limit_report {
            record["limitReport"] = json!(report);
        }
        let mut attempts = t["attempts"].as_array().cloned().unwrap_or_default();
        attempts.retain(|a| a["startedAt"] != record["startedAt"]);
        attempts.push(record.clone());
        let tried: Vec<String> = attempts
            .iter()
            .filter_map(|a| a["executor"].as_str().map(str::to_owned))
            .collect();
        t["attempts"] = json!(attempts);
        t["executorExitReceipt"] = json!({"attempt": attempt, "providerId": "pacer-exec-direct",
            "dir": r.dir.to_string_lossy(), "startedAt": r.started_at, "exitCode": code});
        if seen.unverified {
            t["executorExitReceipt"]["unverified"] = json!(true);
        }
        if let Some(m) = t.as_object_mut() {
            for k in [
                "pendingAttempt",
                "attemptStartedAt",
                "question",
                "runnerPid",
                "startIntent",
                // The turn this attempt resumed with is delivered or lost with it.
                "harnessResume",
                "resumeTurn",
                "restartResume",
            ] {
                m.remove(k);
            }
        }
        let retry = (limit || broken.is_some()) && !stop_pending && tried.len() < MAX_ATTEMPTS;
        // M6: a retry or answer that resumed a session the harness refused starts once more as
        // a fresh attempt, as TS did. `restartResume` is gone after this settle, so it is once.
        let refused = !limit
            && !seen.timed_out
            && code != 0
            && !stop_pending
            && task["restartResume"] == true
            && task["harnessResume"].as_str().is_some_and(|id| {
                seen.resume_refused.as_deref() == Some(id)
                    || (r.driver == pacer_agents::claude::DRIVER_ID && stderr_refused(&stderr, id))
            });
        let fresh = refused && !retry && tried.len() < MAX_ATTEMPTS;
        let status = if fresh {
            t["state"] = json!("queued");
            t["queue"] = json!({
                "reason": "waiting_retry",
                "detail": "The session could not be resumed; starting afresh",
                "since": now, "position": 1, "nextAt": now,
            });
            if let Some(m) = t.as_object_mut() {
                for k in ["executor", "run", "result"] {
                    m.remove(k);
                }
            }
            "resume_refused"
        } else if retry {
            t["state"] = json!("queued");
            t["queue"] = json!({"reason": "no_slot", "since": now});
            t["fallbackPending"] = json!(true);
            if let Some(m) = t.as_object_mut() {
                m.remove("executor");
                m.remove("run");
            }
            if limit { "limit" } else { "broken" }
        } else if question && !stop_pending {
            // R41: a final text that asks stores needs_input, as TS (FIX18: no settledAt).
            t["state"] = json!("needs_input");
            t["question"] = json!({"text": output, "at": now});
            if let Some(m) = t.as_object_mut() {
                m.remove("run");
                m.remove("runnerPid");
            }
            "needs_input"
        } else {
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
            let mut report = if output.is_empty() {
                tail(&stderr, 2000).to_owned()
            } else {
                output.clone()
            };
            if status == "stopped" {
                // R46 texts (`api.ts`): a verified exit, or a cleanup that could not be confirmed.
                report = if seen.unverified {
                    "Stop requested; cleanup was not confirmed; settled without a verified exit"
                        .to_owned()
                } else {
                    "Executor exited after stop was requested".to_owned()
                };
            } else if seen.lost && output.is_empty() {
                report =
                    "the executor was lost: its wrapper ended without a recorded exit".to_owned();
            } else if status == "limit" {
                report = format!("every executor tried hit a limit ({})", tried.join(", "));
                if tried.len() >= MAX_ATTEMPTS {
                    report = format!("attempt limit reached ({MAX_ATTEMPTS}); {report}");
                }
                if let Some(last) = &limit_report {
                    report = format!("{report}\n\n{last}");
                }
            } else if let Some(reason) = &broken {
                report = format!("executor not working: {reason}");
            } else if refused {
                // The one fresh attempt would pass the budget: the refusal is the reason.
                report = format!(
                    "the harness refused to resume its session and the attempt limit \
                     ({MAX_ATTEMPTS}) is reached\n\n{report}"
                );
            } else if seen.timed_out {
                report = format!(
                    "timed out after {} min\n{report}",
                    (r.timeout_s / 60.0).round()
                );
            }
            // The wrapper's own protocol-journal failure (X6: the cap) is the reason, said first.
            if !matches!(status, "done" | "stopped")
                && let Some((code, message)) = journal_failure(failure, &r.dir)
            {
                report = format!("{code}: {message}\n\n{report}");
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
            t["result"]["resumeRejected"] = json!(
                !limit
                    && !seen.timed_out
                    && code != 0
                    && task["harnessResume"].as_str().is_some_and(|id| {
                        seen.resume_refused.as_deref() == Some(id)
                            || (r.driver == pacer_agents::claude::DRIVER_ID
                                && stderr_refused(&stderr, id))
                    })
            );
            t["state"] = json!(status);
            if let Some(m) = t.as_object_mut() {
                for k in ["run", "executor", "runnerPid", "queue", "fallbackPending"] {
                    m.remove(k);
                }
            }
            status
        };
        *outcome.borrow_mut() = status.to_owned();
        record["outcome"] = json!(status);
        *usage_record.borrow_mut() = record;
    };
    let after = |db: &rusqlite::Connection, task: &Value| {
        pacer_lifecycle::work_grants::revoke_work_grants(db, &r.id)
            .map_err(|e| pacer_store::StoreError::Admission(e.message))?;
        db.execute(
            "UPDATE enforcement_tokens SET revoked=1 WHERE task_id=?",
            [&r.id],
        )
        .map_err(|e| pacer_store::StoreError::Admission(e.to_string()))?;
        usage::upsert(
            db,
            task,
            attempt,
            &usage_record.borrow(),
            &tokens,
            Some(&account),
            now,
        )
        .map_err(|e| pacer_store::StoreError::Admission(e.to_string()))
    };
    let result = store::settle_write(&inner.home, &r.id, now, write, after, &|_| {});
    let _ = std::fs::write(r.dir.join("report.md"), &output);
    if let Err(e) = result {
        crate::activity::record(ctx, crate::activity::Note::SettleFailed, &r.id, &e);
        return false;
    }
    true
}

/// A stop that landed before any executor ran: the task is `stopped` with no attempt on the
/// record (FIX16: "Stopped before an executor ran" only when no attempt started before).
pub(crate) fn stopped_unlaunched(
    inner: &Inner,
    task: &Value,
    refusal: &super::prepare::Refusal,
) -> Result<(), String> {
    let id = task["id"].as_str().unwrap_or("");
    settle_stopped_without_run(&inner.home, id, Some(&refusal.executor))
}

/// Writes `stopped` for a task that was reserved or requeued and never reached an executor
/// this time, and drops the run, the slot and the stop request with it.
pub(crate) fn settle_stopped_without_run(
    home: &std::path::Path,
    id: &str,
    executor: Option<&str>,
) -> Result<(), String> {
    let now = pacer_foundation::ctx::unix_now();
    store::try_update(home, id, now, |t| {
        // A compare-and-swap on the state: a task that is no longer running (settled by a
        // concurrent writer) is left as it is.
        if t["state"] != "running" {
            return;
        }
        if let Some(m) = t.as_object_mut() {
            for k in [
                "pendingAttempt",
                "attemptStartedAt",
                "startIntent",
                "run",
                "executor",
                "runnerPid",
                "queue",
                "fallbackPending",
                "stopPending",
                "harnessResume",
                "resumeTurn",
                "restartResume",
            ] {
                m.remove(k);
            }
        }
        let ran = t["attempts"].as_array().is_some_and(|a| !a.is_empty());
        t["result"] = json!({"status": "stopped", "executor": executor, "model": null,
            "files": "", "backend": "direct",
            "report": if ran { "stopped before the next executor ran" } else { "stopped before an executor ran" }});
        t["state"] = json!("stopped");
    })
    .map(|_| ())
}

/// A guard that could not report its denial to the service left a marker (`runner.ts` `:1108`):
/// the loss goes on the attempt's decision and in an `enforcement.lost` event, and the marker is
/// removed. A marker nobody can account for stays out of the record when the task is not strict.
fn guard_failure(inner: &Inner, r: &Ready, now: f64) {
    let marker = super::strict::marker_path(&inner.home, &r.id, r.attempt);
    if !marker.exists() {
        return;
    }
    let _ = std::fs::remove_file(&marker);
    let Ok(mut state) = pacer_lifecycle::AdmissionState::open(&inner.home) else {
        return;
    };
    if !state
        .work(&r.id)
        .ok()
        .flatten()
        .is_some_and(|w| w["options"]["delegationEnforcement"] == "strict")
    {
        return;
    }
    let Ok(db) = state.tasks.connection() else {
        return;
    };
    let reason = "Native guard could not report its denial to the service";
    let row: Option<String> = db
        .query_row(
            "SELECT data FROM work_decisions WHERE task_id=? AND attempt=?",
            rusqlite::params![r.id, r.attempt as i64],
            |row| row.get(0),
        )
        .ok();
    if let Some(data) = row {
        let mut data: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        let mut enforcement = data["enforcement"].clone();
        if !enforcement.is_object() {
            enforcement = json!({});
        }
        enforcement["loss"] = json!({"at": now, "reason": reason});
        data["enforcement"] = enforcement;
        let _ = db.execute(
            "UPDATE work_decisions SET data=? WHERE task_id=? AND attempt=?",
            rusqlite::params![data.to_string(), r.id, r.attempt as i64],
        );
    }
    let _ = pacer_lifecycle::work_grants::append_work_event(
        db,
        &r.id,
        now,
        "enforcement.lost",
        &json!({"attempt": r.attempt, "runner": r.executor, "reason": reason}),
    );
}

/// Strict work whose native control is not verified at the launch (`runner.ts` `:932`): the
/// dispatch reservation is released and the task waits `waiting_retry` for 30 s, with no attempt
/// recorded and no executor kept. A stop that landed first stays stopped.
pub(crate) fn requeue_unverified(inner: &Inner, task: &Value, detail: &str) -> Result<(), String> {
    let now = pacer_foundation::ctx::unix_now();
    let id = task["id"].as_str().unwrap_or("");
    let detail: String = detail.chars().take(500).collect();
    pacer_lifecycle::AdmissionState::open(&inner.home)
        .map_err(|e| e.0)?
        .tasks
        .connection()
        .map_err(|e| e.to_string())?
        .execute("DELETE FROM work_reservations WHERE task_id=?", [id])
        .map_err(|e| e.to_string())?;
    store::try_update(&inner.home, id, now, |t| {
        if t["state"] != "running" || !t["stopPending"].is_null() {
            return;
        }
        let since = t["queue"]["since"].as_f64().unwrap_or(now);
        if let Some(m) = t.as_object_mut() {
            for k in [
                "pendingAttempt",
                "attemptStartedAt",
                "startIntent",
                "run",
                "executor",
                "runnerPid",
            ] {
                m.remove(k);
            }
        }
        t["state"] = json!("queued");
        t["queue"] = json!({"reason": "waiting_retry", "detail": detail, "since": since,
            "position": 1, "nextAt": now + 30.0});
    })
    .map(|_| ())
}

/// A launch that could not start: the attempt is recorded with its exit. A missing CLI (127)
/// marks the executor broken and falls back like any broken executor; anything else settles
/// `failed`. Errors are returned so the drain requeues the task instead of losing it.
pub(crate) fn refuse(
    inner: &Inner,
    task: &Value,
    refusal: &super::prepare::Refusal,
) -> Result<(), String> {
    let now = pacer_foundation::ctx::unix_now();
    let id = task["id"].as_str().unwrap_or("");
    let broken = refusal.code == 127;
    if broken {
        let _ = mark_broken(&inner.home, &refusal.executor, &refusal.text, now as i64);
    }
    let mut record = json!({"executor": refusal.executor, "model": refusal.model,
        "startedAt": refusal.started_at, "endedAt": now, "exitCode": refusal.code,
        "timedOut": false, "limitHit": false, "log": "",
        "tokens": usage::tokens_json(&usage::Tokens::default(), now)});
    if broken {
        record["brokenReason"] = json!(refusal.text);
    }
    store::try_update(&inner.home, id, now, |t| {
        let mut attempts = t["attempts"].as_array().cloned().unwrap_or_default();
        attempts.retain(|a| a["startedAt"] != record["startedAt"]);
        attempts.push(record.clone());
        let stop_pending = t.get("stopPending").is_some_and(|v| !v.is_null());
        let retry = broken && !stop_pending && attempts.len() < MAX_ATTEMPTS;
        t["attempts"] = json!(attempts);
        if let Some(m) = t.as_object_mut() {
            for k in [
                "pendingAttempt",
                "attemptStartedAt",
                "startIntent",
                "run",
                "executor",
                "runnerPid",
                "queue",
                "harnessResume",
                "resumeTurn",
                "restartResume",
            ] {
                m.remove(k);
            }
        }
        if retry {
            t["state"] = json!("queued");
            t["queue"] = json!({"reason": "no_slot", "since": now});
            t["fallbackPending"] = json!(true);
            return;
        }
        let status = if stop_pending { "stopped" } else { "failed" };
        let report = if broken {
            format!("executor not working: {}", refusal.text)
        } else {
            refusal.text.clone()
        };
        t["result"] = json!({"status": status, "executor": refusal.executor,
            "model": refusal.model, "files": "(no changes)", "report": report,
            "backend": "direct", "code": refusal.code});
        t["state"] = json!(status);
        if let Some(m) = t.as_object_mut() {
            m.remove("fallbackPending");
        }
    })
    .map(|_| ())
}

/// The native CLI can write its structured result to stderr. Ask the same driver
/// for the typed event; ordinary diagnostic text never becomes a refusal.
fn stderr_refused(stderr: &str, requested: &str) -> bool {
    let drivers = pacer_agents::registry();
    let Some(driver) = drivers.get(pacer_agents::claude::DRIVER_ID) else {
        return false;
    };
    stderr.lines().chain(std::iter::once(stderr.trim())).any(|line| {
        let Ok(msg) = serde_json::from_str::<Value>(line) else { return false };
        let frame = JournalLine { seq: 0, dir: Dir::Out, at: 0, msg };
        driver.decode(&frame, &mut DriverState::default()).iter().any(|event| matches!(event, AgentEvent::ResumeRefused { session_id } if session_id == requested))
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use pacer_lifecycle::AdmissionState;

    #[test]
    fn the_acceptance_limit_is_the_one_of_the_stored_brief() {
        let raw = json!({"goal": "g", "repo": "/r", "acceptance_timeout_min": 45, "acceptance_pipefail": true});
        let parsed = pacer_lifecycle::parse_delegate_brief(&raw, "/r").unwrap();
        assert_eq!(
            acceptance_limit(&parsed["brief"]),
            Duration::from_secs(45 * 60)
        );
        assert_eq!(parsed["brief"]["pipefail"], true);
        assert_eq!(acceptance_limit(&json!({})), Duration::from_secs(600));
    }

    #[test]
    fn only_a_protocol_journal_failure_is_reported_as_the_reason() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("failure"),
            json!({"code": "protocol_journal_full", "message": "protocol journal full (256 MiB)"})
                .to_string(),
        )
        .unwrap();
        let expected = Some((
            "protocol_journal_full".to_owned(),
            "protocol journal full (256 MiB)".to_owned(),
        ));
        // The exit frame carries the code alone; the file may be all that is left.
        assert_eq!(
            journal_failure(Some("protocol_journal_full"), dir.path()),
            expected
        );
        assert_eq!(journal_failure(None, dir.path()), expected);
        assert_eq!(journal_failure(Some("handshake_failed"), dir.path()), None);
        let other = tempfile::tempdir().unwrap();
        assert_eq!(journal_failure(None, other.path()), None);
    }

    #[test]
    fn the_failure_file_is_bounded_and_never_read_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let long = "x".repeat(900);
        std::fs::write(
            dir.path().join("failure"),
            json!({"code": "protocol_journal_error", "message": long}).to_string(),
        )
        .unwrap();
        let (_, message) = journal_failure(None, dir.path()).unwrap();
        assert_eq!(message.chars().count(), 500);
        // Past 4 KiB the file no longer parses: nothing is taken from it.
        std::fs::write(
            dir.path().join("failure"),
            json!({"code": "protocol_journal_error", "message": "y".repeat(5000)}).to_string(),
        )
        .unwrap();
        assert_eq!(
            journal_failure(Some("protocol_journal_error"), dir.path())
                .unwrap()
                .1,
            ""
        );
        let other = tempfile::tempdir().unwrap();
        std::fs::write(
            other.path().join("real"),
            json!({"code": "protocol_journal_full", "message": "m"}).to_string(),
        )
        .unwrap();
        std::os::unix::fs::symlink(other.path().join("real"), other.path().join("failure"))
            .unwrap();
        assert_eq!(journal_failure(None, other.path()), None);
    }

    #[test]
    fn a_stop_that_lands_mid_settle_is_seen_on_the_retry() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = AdmissionState::open(dir.path()).unwrap();
        let task = json!({"id": "t-20261211-000000-aaaa", "rev": 1, "brief": {"repo": "/repo", "goal": "g"},
            "state": "queued", "createdAt": 1.0, "attempts": [], "timeoutS": 60,
            "requestedExecutor": null,
            "queue": {"reason": "no_slot", "since": 1.0, "position": 1}});
        state.create(&task, None, None, 1.0).unwrap();
        state
            .tasks
            .transition(
                "t-20261211-000000-aaaa",
                1,
                1.2,
                pacer_store::Transition::Reserve,
                |t| {
                    t["state"] = json!("running");
                    t["run"] = json!({"attempt": 1, "dir": "/x", "state": "spawned"});
                },
            )
            .unwrap();
        let home = dir.path().to_path_buf();
        let seen = RefCell::new(Vec::new());
        let result = store::settle_write(
            &home,
            "t-20261211-000000-aaaa",
            2.0,
            |t| {
                let stopped = t.get("stopPending").is_some_and(|v| !v.is_null());
                seen.borrow_mut().push(stopped);
                t["state"] = json!(if stopped { "stopped" } else { "done" });
            },
            |_, _| Ok(()),
            &|n| {
                if n == 0 {
                    store::try_update(&home, "t-20261211-000000-aaaa", 1.5, |t| {
                        t["stopPending"] = json!({"requestedAt": 1.5});
                    })
                    .unwrap();
                }
            },
        )
        .unwrap();
        assert_eq!(result["state"], "stopped");
        assert_eq!(*seen.borrow(), vec![true]);
    }
}
