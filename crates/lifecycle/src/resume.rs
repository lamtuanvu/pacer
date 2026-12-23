//! `resume_turn` (design §3.3, R48 step 2): settled work gets another attempt on the harness
//! session it already has. One named store transition queues the same task with the session to
//! resume and the first turn to send; the drain launches it like any queued task.
//!
//! The turn is also folded into the brief (`qa` for an answer, `feedback` for a send-back), so an
//! attempt that cannot resume (a driver without `session/load`, a fallback to another executor)
//! starts from a complete brief.
use pacer_store::{StoreError, TaskStore, Transition, is_task_id};
use serde_json::{Value, json};

/// What the turn carries.
#[derive(Clone, Debug)]
pub enum Turn {
    /// The answer to the task's open question (`question.text`).
    Answer(String),
    /// Review feedback (`send_back`).
    Feedback(String),
}

impl Turn {
    /// The text the resumed session receives as its first turn (`Review feedback: <note>`).
    pub fn text(&self) -> String {
        match self {
            Self::Answer(text) => text.clone(),
            Self::Feedback(note) => format!("Review feedback: {note}"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ResumeError {
    #[error("unknown task {0}")]
    UnknownTask(String),
    #[error("{message}")]
    Conflict { message: String, task: Value },
    #[error(transparent)]
    Store(StoreError),
}

impl From<StoreError> for ResumeError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::UnknownTask(id) => Self::UnknownTask(id),
            StoreError::Conflict => Self::Conflict {
                message: "task changed".into(),
                task: Value::Null,
            },
            StoreError::StateChanged { .. } => Self::Conflict {
                message: "task state changed".into(),
                task: Value::Null,
            },
            other => Self::Store(other),
        }
    }
}

const RESUMABLE: [&str; 5] = ["done", "failed", "partial", "limit", "needs_input"];

/// The executor that ran the task last (`result.executor`, then the last attempt, then the one
/// asked for): a harness session belongs to its runner's account.
pub fn last_executor(task: &Value) -> Option<String> {
    let last = task["attempts"]
        .as_array()
        .and_then(|a| a.last())
        .map_or(Value::Null, |a| a["executor"].clone());
    [
        &task["result"]["executor"],
        &task["executor"],
        &last,
        &task["requestedExecutor"],
    ]
    .into_iter()
    .find_map(|v| v.as_str().filter(|s| !s.is_empty()))
    .map(str::to_owned)
}

/// The harness session the next attempt can resume (`canContinue`): the task recorded one, no
/// retry took over its work, and it is not stopped (a stop ended that session on purpose).
pub fn resumable_session(task: &Value) -> Option<&str> {
    let state = task["state"].as_str().unwrap_or_default();
    (RESUMABLE.contains(&state) && task["retriedBy"].is_null())
        .then(|| task["harnessSession"].as_str())
        .flatten()
        .filter(|s| !s.is_empty())
}

/// Queues `id` for a turn on its own harness session. `expect_rev` is the revision the caller
/// checked its conditions against: a change in between is a conflict.
pub fn resume_turn(
    store: &mut TaskStore,
    id: &str,
    expect_rev: i64,
    turn: &Turn,
    now: f64,
) -> Result<Value, ResumeError> {
    if !is_task_id(id) {
        return Err(ResumeError::UnknownTask(id.into()));
    }
    let task = store
        .read(id)?
        .ok_or_else(|| ResumeError::UnknownTask(id.into()))?;
    let conflict = |message: &str, task: Value| ResumeError::Conflict {
        message: message.into(),
        task,
    };
    let Some(session) = resumable_session(&task).map(str::to_owned) else {
        return Err(conflict("task has no session to resume", task));
    };
    let executor = last_executor(&task);
    let text = turn.text();
    store
        .transition(id, expect_rev, now, Transition::ResumeTurn, |t| {
            match turn {
                Turn::Answer(answer) => {
                    let question = t["question"]["text"].clone();
                    let mut qa = t["brief"]["qa"].as_array().cloned().unwrap_or_default();
                    qa.push(json!({"q": question, "a": answer}));
                    t["brief"]["qa"] = Value::Array(qa);
                    if t["question"].is_object() {
                        t["question"]["answer"] = json!(answer);
                        t["question"]["answeredAt"] = json!(now);
                    }
                }
                Turn::Feedback(note) => {
                    let merged = [t["brief"]["feedback"].as_str().unwrap_or(""), note.trim()]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    t["brief"]["feedback"] = json!(merged);
                    if let Some(m) = t.as_object_mut() {
                        m.remove("question");
                    }
                }
            }
            if t["worktree"].is_null()
                && let Some(tree) = t["result"]["worktree"].clone().as_str()
            {
                t["worktree"] = json!(tree);
            }
            if let Some(executor) = &executor {
                t["requestedExecutor"] = json!(executor);
            }
            t["harnessResume"] = json!(session);
            t["resumeTurn"] = json!({"text": text, "kind": match turn {
                Turn::Answer(_) => "answer",
                Turn::Feedback(_) => "feedback",
            }, "at": now});
            t["state"] = json!("queued");
            t["queue"] = json!({
                "reason": "waiting_retry",
                "detail": "Turn requested",
                "since": now,
                "position": 1,
                "nextAt": now,
            });
            if let Some(m) = t.as_object_mut() {
                for field in [
                    "settledAt",
                    "result",
                    "review",
                    "resolved",
                    "resolutionCheckedAt",
                    "reviewRequest",
                    "run",
                    "runnerPid",
                    "childPid",
                    "pendingAttempt",
                    "attemptStartedAt",
                    "progress",
                    "executor",
                    "backend",
                    "fallbackPending",
                    "stopPending",
                ] {
                    m.remove(field);
                }
            }
        })
        .map_err(|error| match error {
            StoreError::Conflict | StoreError::StateChanged { .. } => {
                let current = store.read(id).ok().flatten().unwrap_or(Value::Null);
                let message = if matches!(error, StoreError::Conflict) {
                    "task changed"
                } else {
                    "task state changed"
                };
                conflict(message, current)
            }
            other => ResumeError::from(other),
        })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const ID: &str = "t-20261211-000000-abcd";

    fn seeded(state: &str, extra: Value) -> (tempfile::TempDir, TaskStore) {
        let dir = tempfile::tempdir().unwrap();
        let mut store = TaskStore::open(dir.path()).unwrap();
        let mut task = json!({"id": ID, "rev": 1, "state": state, "createdAt": 1.0,
            "brief": {"goal": "g", "repo": "/repo"}, "attempts": [], "timeoutS": 60,
            "requestedExecutor": null, "harnessSession": "sess-1",
            "result": {"executor": "claude-code", "worktree": "/wt"},
            "question": {"text": "which?", "at": 2.0}});
        task.as_object_mut()
            .unwrap()
            .extend(extra.as_object().cloned().unwrap_or_default());
        store.insert(&task, 1.0).unwrap();
        (dir, store)
    }

    #[test]
    fn an_answer_queues_the_same_task_on_its_session() {
        // The question came from a fallback; the turn is a run of its own.
        let (_dir, mut store) = seeded("needs_input", json!({"fallbackPending": true}));
        let queued = resume_turn(&mut store, ID, 1, &Turn::Answer("left".into()), 5.0).unwrap();
        assert_eq!(queued["state"], "queued");
        assert!(queued.get("fallbackPending").is_none());
        assert_eq!(queued["harnessResume"], "sess-1");
        assert_eq!(queued["resumeTurn"]["text"], "left");
        assert_eq!(queued["requestedExecutor"], "claude-code");
        assert_eq!(queued["worktree"], "/wt");
        assert_eq!(queued["question"]["answer"], "left");
        assert_eq!(queued["brief"]["qa"], json!([{"q": "which?", "a": "left"}]));
        assert!(queued.get("result").is_none());
        assert_eq!(queued["queue"]["reason"], "waiting_retry");
    }

    #[test]
    fn feedback_is_sent_with_its_prefix_and_joins_the_brief() {
        let (_dir, mut store) = seeded(
            "done",
            json!({"brief": {"goal": "g", "repo": "/repo", "feedback": "first"}}),
        );
        let queued = resume_turn(&mut store, ID, 1, &Turn::Feedback("fix it".into()), 5.0).unwrap();
        assert_eq!(queued["resumeTurn"]["text"], "Review feedback: fix it");
        assert_eq!(queued["brief"]["feedback"], "first\n\nfix it");
        assert!(queued.get("question").is_none());
    }

    #[test]
    fn work_without_a_session_stopped_work_and_stale_revisions_are_refused() {
        let (_dir, mut store) = seeded("done", json!({"harnessSession": null}));
        let error = resume_turn(&mut store, ID, 1, &Turn::Answer("a".into()), 5.0).unwrap_err();
        assert!(matches!(error, ResumeError::Conflict { .. }), "{error:?}");
        let (_dir, mut store) = seeded("stopped", json!({}));
        assert!(resume_turn(&mut store, ID, 1, &Turn::Answer("a".into()), 5.0).is_err());
        let (_dir, mut store) = seeded("done", json!({"retriedBy": "t-20261211-000001-aaaa"}));
        assert!(resume_turn(&mut store, ID, 1, &Turn::Answer("a".into()), 5.0).is_err());
        let (_dir, mut store) = seeded("done", json!({}));
        assert!(matches!(
            resume_turn(&mut store, ID, 9, &Turn::Answer("a".into()), 5.0),
            Err(ResumeError::Conflict { .. })
        ));
    }
}
