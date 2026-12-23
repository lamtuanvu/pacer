//! After an accepted doctor-fix task, rerun the doctor and record whether the check now passes
//! (`recheckDiagnostic` in `src/core/doctor-fix.ts`, started by `recheckAfterAccept` in
//! `src/api/ops.ts`). The review itself has already answered: the recheck runs in the
//! background and clients refresh on the `diagnostics` config event.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

use super::doctor_fix::{NativeSteps, Steps, redactor};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use serde_json::{Value, json};

/// Checks the doctor reports only while something is wrong, so their absence is a fix.
const ONLY_WHILE_FAILING: [&str; 3] = ["Executor", "Installs", "Legacy guard"];

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn internal(error: impl ToString) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}

/// `task.review`'s answer, then the recheck in the background for an accepted verdict on a
/// diagnostics fix task. A merge conflict is not an accepted review and rechecks nothing.
pub async fn task_review_then_recheck(
    ctx: &Ctx,
    params: Value,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<Value, CoreError> {
    let (id, accept) = (s(&params["id"]).to_owned(), params["verdict"] == "accept");
    let reply = pacer_task_ops::task_review_native::task_review_core_off_cancellable(
        ctx, params, cancelled,
    )
    .await?;
    if accept && reply["merge"] != "conflict" {
        let ctx = ctx.clone();
        let handle = tokio::spawn(pacer_foundation::blocking::may_block(async move {
            recheck_after_accept(&ctx, &id, &NativeSteps).await
        }));
        if let Ok(mut pending) = PENDING.lock() {
            pending.retain(|h| !h.is_finished());
            pending.push(handle);
        }
    }
    Ok(reply)
}

/// The rechecks still running. A one-shot stdio process waits for them before it exits.
static PENDING: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>> =
    std::sync::Mutex::new(Vec::new());

/// Waits, up to `limit`, for the rechecks started by this process to record their verdicts.
pub async fn drain_pending(limit: std::time::Duration) {
    let handles = PENDING
        .lock()
        .map(|mut pending| std::mem::take(&mut *pending))
        .unwrap_or_default();
    let _ = tokio::time::timeout(limit, async {
        for handle in handles {
            let _ = handle.await;
        }
    })
    .await;
}

/// `recheckAfterAccept`: a failed recheck is an activity line, never an error.
pub(crate) async fn recheck_after_accept(ctx: &Ctx, id: &str, steps: &dyn Steps) {
    let flagged = pacer_store::TaskStore::open(&ctx.pacer_home)
        .ok()
        .and_then(|mut store| store.read(id).ok().flatten())
        .is_some_and(|task| {
            task["diagnosticCheck"]
                .as_str()
                .is_some_and(|n| !n.is_empty())
        });
    if !flagged {
        return;
    }
    if let Err(error) = recheck(ctx, id, steps).await {
        let _ = pacer_store::append_activity(
            ctx,
            json!({"kind": "config", "level": "warn", "taskId": id,
                "text": format!("Diagnostics recheck failed: {}", error.message)}),
        );
    }
}

/// `recheckDiagnostic`: rerun the doctor, then record the verdict on the task, in the
/// activity feed and as a `diagnostics` config change.
pub(crate) async fn recheck(ctx: &Ctx, id: &str, steps: &dyn Steps) -> Result<(), CoreError> {
    let read = |ctx: &Ctx| {
        pacer_store::TaskStore::open(&ctx.pacer_home)
            .map_err(internal)
            .and_then(|mut store| store.read(id).map_err(internal))
    };
    let Some(task) = read(ctx)? else {
        return Ok(());
    };
    let name = s(&task["diagnosticCheck"]).to_owned();
    if name.is_empty() || task["review"]["accepted"] != true {
        return Ok(());
    }
    let report = steps.doctor(ctx).await?;
    let checks = report["checks"].as_array().cloned().unwrap_or_default();
    let check = checks.iter().find(|c| s(&c["name"]) == name);
    // A check missing from the rerun did not pass: its prerequisite may be what broke. The few
    // reported only while something is wrong are fixed when a valid rerun leaves them out.
    let resolved = check.is_none()
        && ONLY_WHILE_FAILING.contains(&name.as_str())
        && checks
            .iter()
            .any(|c| s(&c["name"]) == "Strategy" && s(&c["level"]) == "ok");
    let level = check.map(|c| s(&c["level"]).to_owned());
    let passed = resolved || matches!(level.as_deref(), Some("ok" | "info"));
    let detail = match check {
        Some(check) => redactor(ctx)(s(&check["detail"])),
        None if resolved => "The check no longer reports a problem.".to_owned(),
        None => "The check did not run. Run pacer doctor to see what it depends on.".to_owned(),
    };
    let at = ctx.now;
    pacer_store::TaskStore::open(&ctx.pacer_home)
        .map_err(internal)?
        .update_current(id, ctx.now, |task| {
            task["diagnosticRecheck"] = json!({
                "at": at, "passed": passed, "level": level, "detail": detail});
            Ok(())
        })
        .map_err(internal)?;
    let text = if passed {
        format!("Fixed and rechecked · {name}")
    } else {
        format!("Still failing after fix · {name}: {detail}")
    };
    pacer_store::append_activity(
        ctx,
        json!({"kind": "config", "level": if passed { "info" } else { "warn" },
            "text": text, "taskId": id}),
    )
    .map_err(internal)?;
    pacer_store::publish_config_change(ctx, "diagnostics").map_err(internal)?;
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod drain_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[tokio::test]
    async fn the_drain_waits_for_a_recheck_and_gives_up_on_a_hung_one() {
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = done.clone();
        let quick = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        PENDING.lock().unwrap().push(quick);
        drain_pending(Duration::from_secs(5)).await;
        assert!(done.load(std::sync::atomic::Ordering::SeqCst));

        let hung = tokio::spawn(std::future::pending::<()>());
        PENDING.lock().unwrap().push(hung);
        let started = Instant::now();
        drain_pending(Duration::from_millis(100)).await;
        assert!(started.elapsed() < Duration::from_secs(2));
        // Nothing is left to wait for.
        let started = Instant::now();
        drain_pending(Duration::from_secs(5)).await;
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
