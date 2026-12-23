//! Message turns (S5.6, `src/messaging/turns.ts`): a settled task with pending messages is
//! queued for one more attempt, which claims the messages when it launches and receives them as
//! its turn. Queuing is one named store transition (`resume_turn`), as for an answer or a
//! send-back, so the drain admits and launches the turn like any queued task.
//!
//! The record carries TypeScript's `pendingTurn` (so either runtime can launch the turn and the
//! run-end report can find it) and the native `harnessResume` / `resumeTurn` pair.
use crate::resume::{ResumeError, resumable_session};
use pacer_store::{StoreError, TaskStore, Transition, messages};
use serde_json::{Value, json};

/// Messages kept in a replayed thread, newest first, up to this many bytes.
const REPLAY_BYTES: usize = 64 * 1024;

/// `turnKey`: the attempt the turn will run as, then the task's turn count, so a run that ended
/// before any attempt never reuses an id.
pub fn turn_key(store: &mut TaskStore, task: &Value, replay: bool) -> Result<String, StoreError> {
    let id = task["id"].as_str().unwrap_or_default();
    let attempts = task["attempts"].as_array().map_or(0, Vec::len);
    let turns = messages::turns_for_task(store, id)?;
    Ok(format!(
        "{id}#{}.{}{}",
        attempts + 1,
        turns + 1,
        if replay { "r" } else { "" }
    ))
}

/// Queues `id`'s next message turn on `executor` (`startTurnIfIdle` after its checks). With
/// `replay`, or with no harness session to resume, the attempt starts a fresh session that is
/// given the thread so far. Returns the turn id. `expect_rev` is the revision the caller
/// checked: a change in between is a conflict and nothing is queued.
pub fn queue_message_turn(
    store: &mut TaskStore,
    id: &str,
    expect_rev: i64,
    executor: &str,
    replay: bool,
    now: f64,
) -> Result<String, ResumeError> {
    let task = store
        .read(id)?
        .ok_or_else(|| ResumeError::UnknownTask(id.into()))?;
    let session = (!replay)
        .then(|| resumable_session(&task).map(str::to_owned))
        .flatten();
    let turn = turn_key(store, &task, replay)?;
    let root = messages::root_of(store, &format!("task:{id}"))?;
    messages::record_turn(
        store,
        &messages::TurnRow {
            id: &turn,
            task_id: id,
            root_id: &root,
            at: now,
        },
    )?;
    let mut pending = json!({"id": turn, "executor": executor, "at": now});
    if let Some(session) = &session {
        pending["session"] = json!(session);
    }
    if replay {
        pending["replay"] = json!(true);
    }
    let queued = store.transition(id, expect_rev, now, Transition::ResumeTurn, |t| {
        t["pendingTurn"] = pending.clone();
        t["requestedExecutor"] = json!(executor);
        if t["worktree"].is_null()
            && let Some(tree) = t["result"]["worktree"].clone().as_str()
        {
            t["worktree"] = json!(tree);
        }
        match &session {
            Some(session) => t["harnessResume"] = json!(session),
            None => {
                if let Some(m) = t.as_object_mut() {
                    m.remove("harnessResume");
                }
            }
        }
        t["resumeTurn"] = json!({"kind": "message", "text": "", "at": now, "turn": turn});
        t["state"] = json!("queued");
        t["queue"] = json!({
            "reason": "waiting_retry",
            "detail": "Message turn",
            "since": now,
            "position": 1,
            "nextAt": now,
        });
        // An unanswered question goes with the turn: the messages are the reply.
        if t["question"].is_object()
            && t["question"].get("answer").is_none()
            && let Some(m) = t.as_object_mut()
        {
            m.remove("question");
        }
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
    });
    if let Err(error) = queued {
        // The turn never started: its ledger row goes, or it would never end.
        let _ = messages::discard_turn(store, &turn);
        return Err(match error {
            StoreError::Conflict | StoreError::StateChanged { .. } => ResumeError::Conflict {
                message: "task changed".into(),
                task: store.read(id).ok().flatten().unwrap_or(Value::Null),
            },
            other => ResumeError::from(other),
        });
    }
    Ok(turn)
}

/// How a participant is named in a prompt.
pub fn label(p: &str) -> String {
    match p {
        "human" => "the user".into(),
        "broker" => "pacer".into(),
        _ => match (p.strip_prefix("external:"), p.strip_prefix("task:")) {
            (Some(rest), _) => format!("planner {rest}"),
            (_, Some(rest)) => format!("task {rest}"),
            _ => p.to_owned(),
        },
    }
}

fn text<'a>(m: &'a Value, key: &str) -> &'a str {
    m[key].as_str().unwrap_or_default()
}

/// `renderTurnPrompt` for a headless turn.
pub fn render_turn_prompt(
    store: &mut TaskStore,
    task: &Value,
    messages: &[Value],
) -> Result<String, StoreError> {
    render(store, task, messages, false)
}

/// `renderTurnPrompt` with `live`: a turn sent into the running session (a steer).
pub fn render_live_prompt(
    store: &mut TaskStore,
    task: &Value,
    messages: &[Value],
) -> Result<String, StoreError> {
    render(store, task, messages, true)
}

fn render(
    store: &mut TaskStore,
    task: &Value,
    messages: &[Value],
    live: bool,
) -> Result<String, StoreError> {
    let id = text(task, "id");
    let parent =
        messages::parent_of(store, &format!("task:{id}"))?.unwrap_or_else(|| "human".into());
    let mut blocks = vec![format!(
        "You are continuing pacer task {id} in the same workspace. New messages:"
    )];
    for m in messages {
        let from = text(m, "from");
        blocks.push(format!(
            "--- {} {} from {} ({from}) ---\n{}",
            text(m, "kind"),
            text(m, "id"),
            label(from),
            text(m, "body")
        ));
    }
    blocks.push("---".into());
    let headless = if live {
        ""
    } else {
        " This turn runs headless: do not run `pacer report`."
    };
    blocks.push(format!(
        "Your final response in this turn is sent to {} ({parent}) as your report.{headless}",
        label(&parent)
    ));
    blocks.push(
        "To message another participant or ask a question, run: pacer msg send --to <participant> \"<text>\" [--question]".into(),
    );
    blocks.push(
        if task["brief"]["commitWork"] == json!(true) {
            "Commit your work on the current task branch before you finish; do not push or switch branches."
        } else {
            "Do not commit."
        }
        .into(),
    );
    Ok(blocks.join("\n\n"))
}

/// `renderReplayThread`: for a fresh launch, the task's earlier thread, newest kept when long.
pub fn render_replay_thread(
    store: &mut TaskStore,
    task: &Value,
    current: &[Value],
) -> Result<String, StoreError> {
    let skip: Vec<&str> = current.iter().map(|m| text(m, "id")).collect();
    let thread = messages::thread(store, text(task, "id"), None, Some(1000))?;
    let blocks: Vec<String> = thread
        .iter()
        .filter(|m| !skip.contains(&text(m, "id")) && text(m, "status") != "held")
        .map(|m| {
            let (from, to) = (text(m, "from"), text(m, "to"));
            format!(
                "--- {} {} from {} ({from}) to {} ({to}) ---\n{}",
                text(m, "kind"),
                text(m, "id"),
                label(from),
                label(to),
                text(m, "body")
            )
        })
        .collect();
    let mut kept: Vec<&String> = Vec::new();
    let mut bytes = 0;
    for b in blocks.iter().rev() {
        bytes += b.len();
        if bytes > REPLAY_BYTES {
            break;
        }
        kept.insert(0, b);
    }
    if kept.is_empty() {
        return Ok(String::new());
    }
    let partial = if kept.len() < blocks.len() {
        " (most recent part)"
    } else {
        ""
    };
    let mut out = vec![format!(
        "Your earlier session for this task is unavailable. The conversation so far{partial}:"
    )];
    out.extend(kept.into_iter().cloned());
    Ok(out.join("\n\n"))
}

/// What a message turn's attempt sends.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaimedTurn {
    pub turn: String,
    /// The turn prompt for a resumed session.
    pub prompt: String,
    /// The thread so far, for an attempt that starts a fresh session.
    pub replay: String,
    pub messages: Vec<Value>,
}

/// `claimTurnMessages` at launch: the task's pending messages become this turn's, and the turn
/// prompt is built from them. `None` when the task has no pending turn.
pub fn claim_turn(
    store: &mut TaskStore,
    task: &Value,
    now: f64,
) -> Result<Option<ClaimedTurn>, StoreError> {
    let Some(turn) = task["pendingTurn"]["id"].as_str() else {
        return Ok(None);
    };
    let id = text(task, "id");
    let claimed = messages::claim_pending(store, &format!("task:{id}"), turn, now)?;
    let prompt = render_turn_prompt(store, task, &claimed)?;
    let replay = render_replay_thread(store, task, &claimed)?;
    Ok(Some(ClaimedTurn {
        turn: turn.to_owned(),
        prompt,
        replay,
        messages: claimed,
    }))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const ID: &str = "t-20261211-000000-abcd";

    fn seeded(extra: Value) -> (tempfile::TempDir, TaskStore) {
        let dir = tempfile::tempdir().unwrap();
        let mut store = TaskStore::open(dir.path()).unwrap();
        let mut task = json!({"id": ID, "rev": 1, "state": "done", "createdAt": 1.0,
            "brief": {"goal": "g", "repo": "/r"}, "attempts": [],
            "harnessSession": "sess-1", "result": {"executor": "codex", "worktree": "/w"},
            "source": "planner"});
        if let (Some(t), Some(e)) = (task.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                t.insert(k.clone(), v.clone());
            }
        }
        store.insert(&task, 1.0).unwrap();
        (dir, store)
    }

    fn send(store: &mut TaskStore, body: &str, at: f64) {
        let to = format!("task:{ID}");
        let m = messages::NewMessage {
            task_id: Some(ID),
            root_id: &to,
            from: "human",
            to: &to,
            kind: "message",
            body,
            reply_to: None,
            request_id: None,
            held: false,
        };
        messages::insert(store, &m, at).unwrap();
    }

    #[test]
    fn a_turn_queues_on_the_session_and_claims_at_launch() {
        let (_d, mut store) = seeded(json!({"fallbackPending": true}));
        send(&mut store, "please add tests", 2.0);
        let turn = queue_message_turn(&mut store, ID, 1, "codex", false, 3.0).unwrap();
        assert_eq!(turn, format!("{ID}#1.1"));
        let t = store.read(ID).unwrap().unwrap();
        assert_eq!(t["state"], "queued");
        assert_eq!(t["harnessResume"], "sess-1");
        assert_eq!(t["pendingTurn"]["session"], "sess-1");
        assert_eq!(t["worktree"], "/w");
        assert!(t.get("fallbackPending").is_none());
        assert!(t["result"].is_null());
        let claimed = claim_turn(&mut store, &t, 4.0).unwrap().unwrap();
        assert_eq!(claimed.turn, turn);
        assert_eq!(claimed.messages.len(), 1);
        assert!(
            claimed.prompt.contains("please add tests"),
            "{}",
            claimed.prompt
        );
        assert!(claimed.prompt.contains("(external:planner) as your report"));
        // A second launch of the same turn sends the same messages, not a second copy.
        let again = claim_turn(&mut store, &t, 5.0).unwrap().unwrap();
        assert_eq!(again.messages, claimed.messages);
        // The turn id is used once.
        assert_eq!(messages::turns_for_task(&mut store, ID).unwrap(), 1);
    }

    #[test]
    fn a_stale_revision_queues_nothing() {
        let (_d, mut store) = seeded(json!({}));
        assert!(matches!(
            queue_message_turn(&mut store, ID, 9, "codex", false, 3.0),
            Err(ResumeError::Conflict { .. })
        ));
        assert_eq!(store.read(ID).unwrap().unwrap()["state"], "done");
        // No turn row is left behind to never end.
        assert_eq!(messages::turns_for_task(&mut store, ID).unwrap(), 0);
    }

    #[test]
    fn a_replay_starts_fresh_with_the_thread() {
        let (_d, mut store) = seeded(json!({}));
        send(&mut store, "earlier", 1.5);
        let t = store.read(ID).unwrap().unwrap();
        // The earlier message was read by an earlier turn.
        messages::claim_pending(&mut store, &format!("task:{ID}"), "old", 1.6).unwrap();
        send(&mut store, "now", 2.0);
        let turn = queue_message_turn(
            &mut store,
            ID,
            t["rev"].as_i64().unwrap(),
            "claude-code",
            true,
            3.0,
        )
        .unwrap();
        assert!(turn.ends_with('r'));
        let t = store.read(ID).unwrap().unwrap();
        assert!(t["harnessResume"].is_null());
        let claimed = claim_turn(&mut store, &t, 4.0).unwrap().unwrap();
        assert!(claimed.replay.contains("earlier"), "{}", claimed.replay);
        assert!(!claimed.replay.contains("--- message") || !claimed.replay.contains("\nnow"));
    }
}
