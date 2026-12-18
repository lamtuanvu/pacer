//! `admitTurn` (`src/messaging/turns.ts`): a message turn is a new attempt, so it passes the
//! same policy plugins as one before anything starts. The `delegate` decision runs for the
//! task's brief and executor; a live steer (typing into the running session) also asks the
//! `route` decision over the one executor that can take it. A veto, a failure under a closed
//! policy, or a policy that cannot be consulted holds the turn: its messages stay pending, the
//! reason goes to the task's activity and to the messages' senders, and no process starts.
//!
//! The gate is the one `task.delegate` asks (`pacer_lifecycle::policy::gate`): plugins, mode
//! and failure rules are not restated here. A queued (not live) turn's `route` decision and the
//! project's executor selection are asked by the drain when it launches the turn.
use crate::{open, run_end, session_agent, store_error, text};
use pacer_foundation::{Ctx, api::CoreError};
use pacer_lifecycle::policy::{PolicyGate, PolicyMode, PolicyPoint, PolicyRefusal, gate};
use pacer_store::{TaskStore, messages};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// One decision's lifetime (the admission gate's, `pacer-lifecycle` `admit`).
const POLICY_DEADLINE: Duration = Duration::from_secs(10);
/// How often admission is repeated when policy or the task changes under it.
const ADMIT_TRIES: usize = 3;

/// Why policy holds a task's next message turn (`TurnHold`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hold {
    pub reason: String,
    pub plugin: Option<String>,
}

impl Hold {
    fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            plugin: None,
        }
    }

    pub(crate) fn value(&self) -> Value {
        let mut hold = json!({"reason": self.reason});
        if let Some(plugin) = &self.plugin {
            hold["plugin"] = json!(plugin);
        }
        hold
    }
}

fn refusal(refusal: PolicyRefusal) -> Hold {
    match refusal {
        PolicyRefusal::Unavailable(reason) => Hold::new(reason),
        PolicyRefusal::NotAllowed { reason, plugin } => Hold {
            reason,
            plugin: Some(plugin),
        },
    }
}

/// `context()`: what the decision was made about, so a change under it is noticed.
fn context(t: &Value, gate: &PolicyGate) -> String {
    let worktree = t["worktree"]
        .as_str()
        .or_else(|| t.pointer("/result/worktree").and_then(Value::as_str));
    json!({"executor": session_agent(t), "state": t["state"],
        "attempts": t["attempts"].as_array().map(Vec::len), "kind": t["kind"],
        "repo": t.pointer("/brief/repo"), "repoKey": t.pointer("/repo/key"),
        "identityUnverified": t.pointer("/repo/identityUnverified"), "worktree": worktree,
        "policy": format!("{:?}", gate.snapshot)})
    .to_string()
}

fn placement(t: &Value) -> Value {
    let mode = t.pointer("/placement/mode").and_then(Value::as_str);
    let requested = t
        .pointer("/placement/requested")
        .and_then(Value::as_str)
        .filter(|r| matches!(*r, "current" | "new"));
    json!(mode.or(requested).unwrap_or("auto"))
}

fn closed(gate: &PolicyGate) -> bool {
    gate.snapshot.closed()
        || gate
            .hooks
            .iter()
            .any(|hook| hook.mode() == PolicyMode::Closed)
}

/// One pass of the decisions over the task as read. `Ok(None)`: admitted.
fn decide(gate: &PolicyGate, t: &Value, live: bool) -> Option<Hold> {
    let prior = session_agent(t).map_or(Value::Null, Value::String);
    let input = json!({"goal": t.pointer("/brief/goal"), "repo": t.pointer("/brief/repo"),
        "kind": t.get("kind").cloned().unwrap_or(Value::Null), "requestedExecutor": prior,
        "placement": placement(t)});
    let outcome = match gate.apply(
        PolicyPoint::Delegate,
        &input,
        Instant::now() + POLICY_DEADLINE,
    ) {
        Ok(outcome) => outcome,
        Err(r) => return Some(refusal(r)),
    };
    // A message turn takes no amendment (`validateDelegate: () => false`): one fails the
    // decision, which a closed policy holds and an open one ignores.
    let amended = ["kind", "requestedExecutor", "placement"].iter().any(|k| {
        outcome.input.get(*k).unwrap_or(&Value::Null) != input.get(*k).unwrap_or(&Value::Null)
    });
    if amended && closed(gate) {
        return Some(Hold::new("Policy decision failed"));
    }
    if live {
        let route = json!({"taskId": t["id"], "candidates": [prior]});
        match gate.apply(PolicyPoint::Route, &route, Instant::now() + POLICY_DEADLINE) {
            Ok(outcome) => {
                if outcome.input["candidates"]
                    .as_array()
                    .is_some_and(Vec::is_empty)
                {
                    return Some(Hold::new(
                        "No executor is admitted for this task's next turn",
                    ));
                }
            }
            Err(r) => return Some(refusal(r)),
        }
    }
    None
}

/// `admitTurn`: asks policy about task `id`'s next turn (`live` for a steer into its running
/// session). Policy runs outside every lock; a task or policy that changed meanwhile asks
/// again, and one that keeps changing holds the turn. `Ok(None)` admits it.
pub(crate) fn admit(
    ctx: &Ctx,
    store: &mut TaskStore,
    id: &str,
    live: bool,
) -> Result<Option<Hold>, CoreError> {
    let mut last = String::new();
    for _ in 0..ADMIT_TRIES {
        let Some(t) = store.read(id).map_err(store_error)? else {
            return Ok(None);
        };
        let before = gate(ctx);
        let fingerprint = context(&t, &before);
        if let Some(hold) = decide(&before, &t, live) {
            // A hold decided about a context that changed is not trusted: ask again.
            let now = store.read(id).map_err(store_error)?;
            if now.is_some_and(|n| context(&n, &gate(ctx)) == fingerprint) {
                return Ok(Some(hold));
            }
            last = "Policy context changed".into();
            continue;
        }
        let now = store.read(id).map_err(store_error)?;
        if now.is_some_and(|n| context(&n, &gate(ctx)) == fingerprint) {
            return Ok(None);
        }
        last = "Policy context changed".into();
    }
    Ok(Some(Hold::new(format!(
        "Project policy changed while this task's next turn was admitted ({last})"
    ))))
}

/// `reportHold`: tell each sender of a held turn's messages why they wait, once per set of
/// pending messages.
pub(crate) fn report_hold(ctx: &Ctx, id: &str, hold: &Hold) -> Result<(), CoreError> {
    let mut store = open(ctx)?;
    let to = format!("task:{id}");
    let pending = messages::pending_for(&mut store, &to).map_err(store_error)?;
    let Some(last) = pending
        .last()
        .and_then(|m| text(m, "id"))
        .map(str::to_owned)
    else {
        return Ok(());
    };
    let mut senders: Vec<&str> = Vec::new();
    for from in pending.iter().filter_map(|m| text(m, "from")) {
        if from != to && !senders.contains(&from) {
            senders.push(from);
        }
    }
    let request = |from: &str| format!("held:{last}:{from}");
    let mut fresh = false;
    for from in &senders {
        fresh |= messages::by_request(&mut store, &to, &request(from))
            .map_err(store_error)?
            .is_none();
    }
    if fresh {
        let _ = pacer_store::append_activity(
            ctx,
            json!({"kind": "message", "level": "warn", "taskId": id,
                "text": format!("Messages to task {id} are held: {}", hold.reason)}),
        );
    }
    let body = format!(
        "Messages to task {id} are held by project policy and stay pending: {}. They are delivered with the next message once policy admits a turn.",
        hold.reason
    );
    for from in senders {
        run_end::report(ctx, &mut store, id, from, "[held]", &body, &request(from))?;
    }
    Ok(())
}
