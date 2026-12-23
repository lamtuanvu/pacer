//! An answer for a question an interactive agent asked and still waits on
//! (`answerLiveTask`, `src/core/tasks.ts`): it is typed into the agent's own terminal. The answer
//! is reserved on the record first, since the agent may ask again right after it was typed, and
//! it is taken back only when nothing can have reached the agent.
use pacer_foundation::Ctx;
use pacer_session_host::type_in::{TypeResult, TypeTiming, type_into_session};
use pacer_sessions::{dirs::session_socket, reports::clear_held_report, run::read_run};
use pacer_store::{StoreError, TaskStore};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub enum Refused {
    /// Nothing was typed.
    Conflict(String),
    /// The session failed; the text may have reached the agent when `uncertain`.
    Unavailable {
        message: String,
        uncertain: bool,
    },
    Store(StoreError),
}

/// `directInputAvailable`: a local run whose terminal takes input now.
pub fn input_available(task: &Value) -> bool {
    let run = &task["run"];
    if task["state"] != "running"
        || !run["host"].is_null()
        || run["takeover"] == true
        || !task["stopPending"].is_null()
    {
        return false;
    }
    let Some(dir) = run["dir"].as_str() else {
        return false;
    };
    let state = read_run(Path::new(dir));
    state.alive && state.exit.is_none() && state.interactive == Some(true)
}

fn open_question(task: &Value) -> bool {
    task["question"].is_object() && task["question"].get("answer").is_none_or(Value::is_null)
}

/// Types `text` as the answer to the open question of `id` at revision `rev`.
pub fn answer(
    ctx: &Ctx,
    store: &mut TaskStore,
    id: &str,
    rev: i64,
    text: &str,
) -> Result<Value, Refused> {
    let reserved = store
        .with_task_lock(id, |locked| -> Result<Value, StoreError> {
            let task = locked.read()?;
            if task["rev"].as_i64() != Some(rev) {
                return Err(StoreError::Conflict);
            }
            if !input_available(&task) || !open_question(&task) {
                return Err(StoreError::Unchanged);
            }
            locked.update(rev, ctx.now, |t| {
                t["question"]["answer"] = json!(text);
                t["question"]["answeredAt"] = json!(ctx.now);
            })
        })
        .map_err(|e| match e {
            StoreError::Unchanged => {
                Refused::Conflict("task is not waiting for a live answer".into())
            }
            StoreError::Conflict => Refused::Conflict("task changed".into()),
            other => Refused::Store(other),
        })?;
    let dir = PathBuf::from(reserved["run"]["dir"].as_str().unwrap_or_default());
    let same = |t: &Value| {
        t["run"]["dir"] == reserved["run"]["dir"] && t["question"] == reserved["question"]
    };
    let home = ctx.pacer_home.clone();
    let mut ready = || {
        TaskStore::open(&home)
            .ok()
            .and_then(|mut s| s.read(id).ok().flatten())
            .is_some_and(|t| same(&t) && input_available(&t))
    };
    let typed = type_into_session(
        &session_socket(&dir),
        text,
        &TypeTiming::default(),
        &mut ready,
    );
    let refused = match typed {
        Ok(TypeResult::Typed) => {
            clear_held_report(&dir);
            return store
                .read(id)
                .map_err(Refused::Store)
                .map(|t| t.unwrap_or(reserved));
        }
        Ok(TypeResult::Refused(who)) => Refused::Conflict(format!(
            "The terminal is controlled from {}; nothing was typed",
            who.unwrap_or_else(|| "another viewer".into())
        )),
        Ok(TypeResult::Pending(reason)) => Refused::Conflict(format!(
            "Not delivered: {reason}. Nothing was typed; try again"
        )),
        Ok(TypeResult::Busy) => Refused::Conflict(
            "The task's run or question changed before delivery; nothing was typed".into(),
        ),
        Err(e) => Refused::Unavailable {
            message: format!("Interactive input failed: {}", e.message),
            uncertain: e.input_attempted,
        },
    };
    // After a write the answer may be in the agent: it is never erased or sent again.
    if !matches!(
        refused,
        Refused::Unavailable {
            uncertain: true,
            ..
        }
    ) {
        store
            .update_current(id, ctx.now, |t| {
                if !same(t) {
                    return Err(StoreError::Unchanged);
                }
                if let Some(question) = t["question"].as_object_mut() {
                    question.remove("answer");
                    question.remove("answeredAt");
                }
                Ok(())
            })
            .map(drop)
            .or_else(|e| match e {
                StoreError::Unchanged => Ok(()),
                other => Err(Refused::Store(other)),
            })?;
    }
    Err(refused)
}
