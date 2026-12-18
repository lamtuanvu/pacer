//! `admitTurn` (`src/messaging/turns.ts`): a message turn is a new attempt, so it passes the
//! same policy plugins as one before anything starts. The `delegate` decision runs for the
//! task's brief and executor; a live steer (typing into the running session) also asks the
//! `route` decision over the one executor that can take it. A veto, a failure under a closed
//! policy, or a policy that cannot be consulted holds the turn: its messages stay pending, the
//! reason goes to the task's activity and to the messages' senders, and no process starts.
//!
//! The gate is the one `task.delegate` asks (`pacer_lifecycle::policy::gate`): plugins, mode
//! and failure rules are not restated here. After `delegate`, the turn's candidate executors (the
//! prior one first, then its routing rule's local headless executors, within the repository's
//! project selection) go through the `route` decision; the prior executor resumes the session
//! while policy admits it, otherwise the first admitted executor replays the thread. The drain asks
//! `route` again when it launches the turn.
use crate::{open, run_end, session_agent, store_error, text};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_lifecycle::policy::{PolicyGate, PolicyMode, PolicyPoint, PolicyRefusal, gate};
use pacer_messaging_ops::msg_writes::headless_turn;
use pacer_routing::project::{Selection, project_selection};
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

/// `context()`: what the decision was made about, so a change under it is noticed. The strategy
/// and project policy are part of it (`revalidateSelection`).
fn context(ctx: &Ctx, t: &Value, gate: &PolicyGate) -> String {
    let worktree = t["worktree"]
        .as_str()
        .or_else(|| t.pointer("/result/worktree").and_then(Value::as_str));
    let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home).ok();
    let projects = pacer_lifecycle::read_project_strategies(&ctx.pacer_home).ok();
    json!({"executor": session_agent(t), "state": t["state"],
        "attempts": t["attempts"].as_array().map(Vec::len), "kind": t["kind"],
        "repo": t.pointer("/brief/repo"), "repoKey": t.pointer("/repo/key"),
        "identityUnverified": t.pointer("/repo/identityUnverified"), "worktree": worktree,
        "strategy": strategy, "projects": projects,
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

/// The repository key and its project selection (none when the project is unrestricted).
type Found = (String, Option<Selection>);

/// `turnSelection`: the repository's project executor selection, resolved as the runner resolves
/// it. `None` when the project is unrestricted (or no strategy can be read). An identity the
/// policy cannot establish holds the turn.
fn selection(ctx: &Ctx, t: &Value, strategy: &Value) -> Result<Found, Result<CoreError, Hold>> {
    let projects = pacer_lifecycle::read_project_strategies(&ctx.pacer_home)
        .map_err(|e| Err(Hold::new(e.0)))?;
    let stored = &t["repo"];
    let repo = if stored.is_object() && stored["identityUnverified"] != true {
        stored.clone()
    } else {
        let path = t
            .pointer("/brief/repo")
            .and_then(Value::as_str)
            .unwrap_or("");
        match pacer_dispatch_ops::policy::policy_repo(ctx, path, &projects) {
            Ok(repo) => repo,
            Err(e) if e.code == Code::InvalidInput => return Err(Err(Hold::new(e.message))),
            Err(e) => return Err(Ok(e)),
        }
    };
    let key = repo["key"].as_str().unwrap_or("").to_owned();
    let chosen = project_selection(strategy, &key, &projects);
    Ok((key, chosen))
}

/// `turnCandidates`: the prior executor first, then its routing rule's local headless executors,
/// all within the project selection.
fn candidates(
    ctx: &Ctx,
    t: &Value,
    prior: &str,
    strategy: Option<&Value>,
    chosen: Option<&Selection>,
) -> Vec<String> {
    let allowed = |id: &str| chosen.is_none_or(|s| s.executors.iter().any(|e| e == id));
    let Some(strategy) = strategy else {
        return [prior.to_owned()]
            .into_iter()
            .filter(|id| allowed(id))
            .collect();
    };
    let planner = |id: &str| {
        strategy["runners"][id]["agent"] == strategy["planner"]["agent"]
            && strategy["runners"][id]["account"] == strategy["planner"]["account"]
    };
    // An orchestrator's turn runs on its own executor only: no planner is chosen natively.
    let orchestrate = t["kind"] == "orchestrate";
    let mut out = vec![prior.to_owned()];
    if !orchestrate {
        for id in pacer_engine::executors_for(strategy, t.get("kind").unwrap_or(&Value::Null)) {
            if id != prior
                && !out.contains(&id)
                && strategy["runners"][id.as_str()]["enabled"] != false
                && !planner(&id)
                && headless_turn(ctx, &id)
            {
                out.push(id);
            }
        }
    }
    out.retain(|id| allowed(id));
    out
}

/// What admission decided: the executor the turn runs on, or why it is held.
pub(crate) type Verdict = Result<String, Hold>;

/// One pass of the decisions over the task as read.
fn decide(ctx: &Ctx, gate: &PolicyGate, t: &Value, live: bool) -> Result<Verdict, CoreError> {
    let prior = session_agent(t).unwrap_or_default();
    let input = json!({"goal": t.pointer("/brief/goal"), "repo": t.pointer("/brief/repo"),
        "kind": t.get("kind").cloned().unwrap_or(Value::Null), "requestedExecutor": prior,
        "placement": placement(t)});
    let outcome = match gate.apply(
        PolicyPoint::Delegate,
        &input,
        Instant::now() + POLICY_DEADLINE,
    ) {
        Ok(outcome) => outcome,
        Err(r) => return Ok(Err(refusal(r))),
    };
    // A message turn takes no amendment (`validateDelegate: () => false`): one fails the
    // decision, which a closed policy holds and an open one ignores.
    let amended = ["kind", "requestedExecutor", "placement"].iter().any(|k| {
        outcome.input.get(*k).unwrap_or(&Value::Null) != input.get(*k).unwrap_or(&Value::Null)
    });
    if amended && closed(gate) {
        return Ok(Err(Hold::new("Policy decision failed")));
    }
    let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home).ok();
    let (key, chosen) = match strategy.as_ref().map(|s| selection(ctx, t, s)) {
        None => (None, None),
        Some(Ok((key, chosen))) => (Some(key), chosen),
        Some(Err(Ok(error))) => return Err(error),
        Some(Err(Err(hold))) => return Ok(Err(hold)),
    };
    let list = candidates(ctx, t, &prior, strategy.as_ref(), chosen.as_ref());
    // A live delivery types into the prior executor's session, so only that executor can take it.
    if list.is_empty() || (live && !list.contains(&prior)) {
        return Ok(Err(Hold::new(format!(
            "No executor that project policy allows for {} can run this task's next turn",
            key.as_deref().unwrap_or("this repository")
        ))));
    }
    let asked = if live { vec![prior.clone()] } else { list };
    let route = json!({"taskId": t["id"], "candidates": asked});
    let admitted: Vec<String> =
        match gate.apply(PolicyPoint::Route, &route, Instant::now() + POLICY_DEADLINE) {
            Ok(outcome) => outcome.input["candidates"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|c| asked.iter().any(|a| a == c))
                .map(str::to_owned)
                .collect(),
            Err(r) => return Ok(Err(refusal(r))),
        };
    let executor = if admitted.contains(&prior) {
        Some(prior)
    } else {
        admitted.first().cloned()
    };
    Ok(executor.ok_or_else(|| Hold::new("No executor is admitted for this task's next turn")))
}

/// `admitTurn`: asks policy about task `id`'s next turn (`live` for a steer into its running
/// session). Policy runs outside every lock; a task or policy that changed meanwhile asks
/// again, and one that keeps changing holds the turn.
pub(crate) fn admit(
    ctx: &Ctx,
    store: &mut TaskStore,
    id: &str,
    live: bool,
) -> Result<Option<Verdict>, CoreError> {
    let mut last = String::new();
    for _ in 0..ADMIT_TRIES {
        let Some(t) = store.read(id).map_err(store_error)? else {
            return Ok(None);
        };
        let before = gate(ctx);
        let fingerprint = context(ctx, &t, &before);
        let verdict = decide(ctx, &before, &t, live)?;
        let now = store.read(id).map_err(store_error)?;
        if now.is_some_and(|n| context(ctx, &n, &gate(ctx)) == fingerprint) {
            return Ok(Some(verdict));
        }
        last = "Policy context changed".into();
    }
    Ok(Some(Err(Hold::new(format!(
        "Project policy changed while this task's next turn was admitted ({last})"
    )))))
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
