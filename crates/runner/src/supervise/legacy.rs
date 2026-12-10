//! Attempts of the TypeScript runner at cutover (X4, X5, F2, V5): a run directory with no
//! `launch.json` belongs to `run.sh` or `_session`, which has no control socket and no journal.
//! It is not driven and not killed while it runs; when its wrapper has ended, the task settles
//! from the `exit` receipt and the TypeScript report file, or `partial` "finished under the
//! previous version".
use super::Report;
use crate::attempt::{AttemptRunner, store};
use pacer_exec::{
    launch::read_exit,
    procs::{is_wrapper_command, table},
};
use pacer_foundation::Ctx;
use serde_json::{Value, json};
use std::path::Path;

/// A run directory the native wrapper did not prepare.
pub(super) fn is_legacy(dir: &Path) -> bool {
    dir.is_dir()
        && !dir.join("launch.json").exists()
        && ["run.sh", "exit", "pid", "report.json"]
            .iter()
            .any(|f| dir.join(f).exists())
}

/// The TypeScript report file: `{status: "done" | "failed", ...}` with the text under one of the
/// names it has used.
fn read_report(dir: &Path) -> Option<(String, String)> {
    let value: Value =
        serde_json::from_slice(&std::fs::read(dir.join("report.json")).ok()?).ok()?;
    let status = value["status"].as_str()?.to_owned();
    let text = ["summary", "report", "text", "message"]
        .iter()
        .find_map(|k| value[*k].as_str())
        .unwrap_or("")
        .to_owned();
    Some((status, text))
}

pub(super) fn task(runner: &AttemptRunner, ctx: &Ctx, task: &Value, report: &mut Report) {
    let inner = runner.inner();
    let id = task["id"].as_str().unwrap_or("").to_owned();
    let dir = std::path::PathBuf::from(task["run"]["dir"].as_str().unwrap_or(""));
    let Some(rows) = table() else {
        report.kept.push(id);
        return;
    };
    let alive = rows
        .iter()
        .any(|p| !p.is_dead() && is_wrapper_command(&p.command, &dir));
    if alive {
        // Left to finish (X4); a handed-over task shows as running again meanwhile (X5).
        if task["state"] == "stopped" {
            let _ = store::try_update(&inner.home, &id, ctx.now, |t| {
                if t["state"] == "stopped" {
                    t["state"] = json!("running");
                }
            });
        }
        return;
    }
    let Some(guard) = inner.claim_active(&id) else {
        return;
    };
    let code = read_exit(&dir);
    let reported = read_report(&dir);
    let attempt = task["run"]["attempt"].clone();
    let started = task["run"]["startedAt"].clone();
    let executor = task["run"]["executor"]
        .as_str()
        .or(task["executor"].as_str())
        .map(str::to_owned);
    let written = store::try_update(&inner.home, &id, ctx.now, |t| {
        if t["state"] == "stopped" {
            // `reattach`: the handed-over task is adopted to be finished.
            t["state"] = json!("running");
        }
        if t["state"] != "running" {
            return;
        }
        let stop = !t["stopPending"].is_null();
        let (status, text) = match (&reported, code) {
            (Some((s, text)), Some(0)) if s == "done" && !stop => ("done", text.clone()),
            (Some((s, text)), _) if s == "failed" && !stop => ("failed", text.clone()),
            _ if stop => (
                "stopped",
                "Executor exited after stop was requested".to_owned(),
            ),
            (_, None) => (
                "failed",
                "the attempt of the previous version ended without a recorded exit".to_owned(),
            ),
            _ => ("partial", "finished under the previous version".to_owned()),
        };
        let mut attempts = t["attempts"].as_array().cloned().unwrap_or_default();
        attempts.push(
            json!({"executor": executor, "model": null, "startedAt": started,
            "endedAt": ctx.now, "exitCode": code.unwrap_or(137), "timedOut": false,
            "limitHit": false, "log": ""}),
        );
        t["attempts"] = json!(attempts);
        t["executorExitReceipt"] = json!({"attempt": attempt, "providerId": "pacer-exec-direct",
            "dir": dir.to_string_lossy(), "startedAt": started, "exitCode": code.unwrap_or(137)});
        t["result"] = json!({"status": status, "executor": executor, "model": null,
            "files": "", "report": text, "backend": "direct"});
        t["state"] = json!(status);
        if let Some(m) = t.as_object_mut() {
            for k in [
                "run",
                "executor",
                "runnerPid",
                "pendingAttempt",
                "attemptStartedAt",
                "stopPending",
                "startIntent",
            ] {
                m.remove(k);
            }
        }
    });
    drop(guard);
    match written {
        Ok(_) => report.settled.push(id),
        Err(_) => report.kept.push(id),
    }
}
