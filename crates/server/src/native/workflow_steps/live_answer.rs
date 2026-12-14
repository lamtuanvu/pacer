//! Structured answers reserve the exact driver request before publishing to the tracker.
//! Reservations survive marker removal, service restart and the question's final CAS.
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_runner::answer::AnswerError;
use pacer_store::TaskStore;
use serde_json::{Value, json};
use std::{
    path::Path,
    time::{Duration, Instant},
};

fn internal(e: impl std::fmt::Display) -> CoreError {
    CoreError::new(Code::Internal, e.to_string())
}
fn delivery_error(e: AnswerError) -> CoreError {
    let code = match e {
        AnswerError::Unreachable => Code::Unavailable,
        AnswerError::Io(_) => Code::Internal,
        _ => Code::Conflict,
    };
    CoreError::new(code, format!("{e:?}"))
}

#[allow(clippy::result_large_err)]
pub(super) fn answer(
    ctx: &Ctx,
    store: &mut TaskStore,
    id: &str,
    body: &str,
    request: &str,
) -> Result<(), CoreError> {
    pacer_foundation::lock::with_lock(
        ctx,
        &format!("structured-answer-{id}"),
        Default::default(),
        || {
            let task = store
                .read(id)
                .map_err(internal)?
                .ok_or_else(|| CoreError::new(Code::NotFound, "unknown asker"))?;
            let mut reservation = task["workflowQuestionDeliveries"][request].clone();
            if reservation.is_null() {
                // A structured marker replaced or cleared before the first reservation
                // must not borrow the driver's newer request.
                let qid = request.strip_prefix("question.answer:")
                    .and_then(|s| s.rsplit_once(':')).map(|(id, _)| id)
                    .ok_or_else(|| internal("invalid structured delivery request"))?;
                let db = pacer_workflow_run::db::open(ctx)?;
                let (text, at): (String, f64) = db.query_row(
                    "SELECT text,created_at FROM workflow_questions WHERE id=? AND asker_task_id=?",
                    rusqlite::params![qid, id], |r| Ok((r.get(0)?, r.get(1)?)),
                ).map_err(internal)?;
                if task["question"]["text"] != text || task["question"]["at"].as_f64() != Some(at) {
                    return Err(delivery_error(AnswerError::NoQuestion));
                }
                let dir = task["run"]["dir"]
                    .as_str()
                    .ok_or_else(|| delivery_error(AnswerError::NoQuestion))?;
                let pid = task["run"]["pid"]
                    .as_i64()
                    .and_then(|p| i32::try_from(p).ok())
                    .ok_or_else(|| delivery_error(AnswerError::AttemptGone))?;
                if !pacer_exec::procs::wrapper_alive(pid, Path::new(dir)) {
                    return Err(delivery_error(AnswerError::AttemptGone));
                }
                let launch = pacer_exec::launch::Launch::read(Path::new(dir)).map_err(internal)?;
                let driver = pacer_agents::registry()
                    .get(&launch.driver)
                    .ok_or_else(|| internal("unknown driver"))?;
                let driver_request = request_at(Path::new(dir), driver.as_ref(), at)
                    .ok_or_else(|| delivery_error(AnswerError::NoQuestion))?;
                reservation = json!({"dir":dir,"pid":pid,"driverRequest":driver_request,"body":body,"deliveryId":request});
                store
                    .update_current(id, ctx.now, |t| {
                        if t["question"] != task["question"] || t["run"] != task["run"] {
                            return Err(pacer_store::StoreError::Conflict);
                        }
                        if !t["workflowQuestionDeliveries"].is_object() {
                            t["workflowQuestionDeliveries"] = json!({});
                        }
                        t["workflowQuestionDeliveries"][request] = reservation.clone();
                        Ok(())
                    })
                    .map_err(|e| match e {
                        pacer_store::StoreError::Conflict => delivery_error(AnswerError::NoQuestion),
                        e => internal(e),
                    })?;
            }
            if reservation["body"] != body {
                return Err(CoreError::new(
                    Code::Conflict,
                    "question already has a reserved answer",
                ));
            }
            deliver(&reservation, ctx.now, Duration::from_secs(20)).map_err(delivery_error)?;
            // Fail after the tracker's durable receipt but before question.answer's CAS.
            #[cfg(feature = "test-seams")]
            if std::fs::remove_file(ctx.pacer_home.join(".test-question-answer-crash")).is_ok() {
                return Err(internal("test seam: crash after live answer delivery"));
            }
            Ok(())
        },
    )
    .map_err(internal)?
}

/// Select from the journal as it stood when the structured question was created.
/// A newer request can never be used, even before the first delivery reservation.
fn request_at(dir: &Path, driver: &dyn pacer_exec::driver::AgentDriver, at: f64) -> Option<Value> {
    use pacer_exec::driver::{AgentEvent, DriverState, RequestKind};
    let mut state = DriverState(Value::Null);
    let mut open = Vec::new();
    let mut torn = 0;
    let _ = pacer_exec::journal::each_from(
        dir,
        0,
        &mut |line| {
            if line.at as f64 > at * 1000.0 {
                return false;
            }
            for event in driver.decode(&line, &mut state) {
                match event {
                    AgentEvent::Request {
                        id,
                        kind: RequestKind::Question,
                        ..
                    } => open.push(id.0),
                    AgentEvent::RequestResolved { id } => open.retain(|q| *q != id.0),
                    _ => {}
                }
            }
            true
        },
        &mut torn,
    );
    open.pop()
}

fn deliver(r: &Value, now: f64, within: Duration) -> Result<(), AnswerError> {
    deliver_interleaved(r, now, within, || {})
}

fn deliver_interleaved(
    r: &Value,
    now: f64,
    within: Duration,
    after_check: impl FnOnce(),
) -> Result<(), AnswerError> {
    let io = |e: std::io::Error| AnswerError::Io(e.to_string());
    let dir = Path::new(r["dir"].as_str().unwrap_or_default());
    // Match the existing runner mailbox encoding. Never reselect from the journal on retry.
    let key: String = r["driverRequest"]
        .to_string()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(64)
        .collect();
    let file = |suffix| dir.join(format!("answer.{key}.{suffix}"));
    let owned = || -> Result<bool, AnswerError> {
        let mut taken = false;
        for suffix in ["taken", "json"] {
            match std::fs::read(file(suffix)) {
                Ok(bytes) => {
                    let v: Value = serde_json::from_slice(&bytes)
                        .map_err(|e| AnswerError::Io(e.to_string()))?;
                    if v["request"] != r["driverRequest"]
                        || v["text"] != r["body"]
                        || v["deliveryId"] != r["deliveryId"]
                    {
                        return Err(AnswerError::Duplicate);
                    }
                    taken |= suffix == "taken";
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(io(e)),
            }
        }
        Ok(taken)
    };
    let result = || -> Result<Option<()>, AnswerError> {
        // The tracker retains the taken payload. Revalidate that exact request,
        // body and delivery identity when reading its receipt, including after races.
        let taken = owned()?;
        match std::fs::read(file("result")) {
            Ok(bytes) => {
                if !taken {
                    return Err(AnswerError::Duplicate);
                }
                let v: Value =
                    serde_json::from_slice(&bytes).map_err(|e| AnswerError::Io(e.to_string()))?;
                if v["request"] != r["driverRequest"]
                    || v["text"] != r["body"]
                    || v["deliveryId"] != r["deliveryId"]
                {
                    return Err(AnswerError::Duplicate);
                }
                if v["ok"] == true {
                    Ok(Some(()))
                } else {
                    Err(AnswerError::Refused(
                        v["error"].as_str().unwrap_or("refused").into(),
                    ))
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(io(e)),
        }
    };
    if result()?.is_some() {
        return Ok(());
    }
    after_check();
    if !file("taken").exists() && !file("json").exists() {
        let pid = r["pid"]
            .as_i64()
            .and_then(|p| i32::try_from(p).ok())
            .ok_or(AnswerError::AttemptGone)?;
        if !pacer_exec::procs::wrapper_alive(pid, dir) {
            return Err(AnswerError::AttemptGone);
        }
        let tmp = dir.join(format!("structured-answer-{}.tmp", uuid::Uuid::new_v4()));
        let payload = json!({"request":r["driverRequest"],"text":r["body"],"at":now,"deliveryId":r["deliveryId"]});
        pacer_foundation::fsutil::write_private(&tmp, payload.to_string().as_bytes())
            .map_err(io)?;
        let linked = std::fs::hard_link(&tmp, file("json"));
        let _ = std::fs::remove_file(tmp);
        if let Err(e) = linked
            && e.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(io(e));
        }
    }
    let end = Instant::now() + within;
    loop {
        if result()?.is_some() {
            return Ok(());
        }
        if Instant::now() >= end {
            // Keep the reservation and mailbox on ambiguous timeout: a retry waits for
            // this request's receipt; it cannot send another answer to a later request.
            return Err(AnswerError::Unreachable);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
#[path = "live_answer_tests.rs"]
mod tests;
