//! Policy plugins for an interactive session (`src/session/agents-admission.ts` and the
//! `prepareDelegate` calls of `src/session/create.ts` and `src/api/ops-session.ts`).
//!
//! A session names its executor and checkout, so a policy may allow it, refuse it or move a new
//! conversation to its own worktree, and nothing else. `delegate` is asked first, then `route`
//! with the one executor as the only candidate.
#![allow(clippy::result_large_err)]
use crate::conversation::internal;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_lifecycle::policy::{
    POLICY_UNASKED, POLICY_UNASKED_HINT, PolicyGate, PolicyOutcome, PolicyPoint, PolicyRefusal,
    gate,
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// The whole decision (TS `POLICY_AGGREGATE_MS`).
const DEADLINE: Duration = Duration::from_secs(10);

/// What a policy may do with the session beyond allowing or refusing it.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Amend {
    /// A new conversation in an existing checkout may be moved to its own worktree.
    Placement,
    /// A resumed conversation keeps its checkout; another amendment fails the decision, which a
    /// closed policy refuses and an open one ignores.
    None,
    /// An agent session added to a task: any other amendment refuses, in both modes.
    Strict,
}

pub(crate) struct Asked<'a> {
    pub task: &'a str,
    pub goal: &'a Value,
    pub repo: &'a str,
    pub kind: Value,
    pub executor: &'a str,
    /// `current` or `new`.
    pub placement: &'a str,
}

fn refuse(refusal: PolicyRefusal) -> CoreError {
    match refusal {
        PolicyRefusal::Unavailable(message) => CoreError::new(Code::Unavailable, message),
        PolicyRefusal::NotAllowed { reason, plugin } => {
            CoreError::new(Code::NotAllowed, reason).hint(format!("plugin {plugin}"))
        }
    }
}

/// The gate waits for the plugin's answer, so it runs off the caller's async thread.
async fn apply(
    gate: &PolicyGate,
    point: PolicyPoint,
    input: Value,
    deadline: Instant,
) -> Result<PolicyOutcome, CoreError> {
    let gate = gate.clone();
    tokio::task::spawn_blocking(move || gate.apply(point, &input, deadline))
        .await
        .map_err(internal)?
        .map_err(refuse)
}

/// Asks the policy plugins about one session and returns the placement they leave it. The caller
/// compares what it decided from before and after: policy runs outside the task's locks.
pub(crate) async fn admit(ctx: &Ctx, asked: Asked<'_>, amend: Amend) -> Result<String, CoreError> {
    let gate = {
        let ctx = ctx.clone();
        tokio::task::spawn_blocking(move || gate(&ctx))
            .await
            .map_err(internal)?
    };
    // Nothing asks again once the session runs, so an open policy refuses here as a closed one does.
    if gate.unasked() {
        return Err(CoreError::new(Code::Unavailable, POLICY_UNASKED).hint(POLICY_UNASKED_HINT));
    }
    let input = json!({"goal": asked.goal, "repo": asked.repo, "kind": asked.kind,
        "requestedExecutor": asked.executor, "placement": asked.placement});
    let deadline = Instant::now() + DEADLINE;
    let outcome = apply(&gate, PolicyPoint::Delegate, input.clone(), deadline).await?;
    let placement = decide(&input, &outcome, gate.snapshot.closed(), amend)?;
    let route = json!({"taskId": asked.task, "candidates": [asked.executor]});
    let outcome = apply(&gate, PolicyPoint::Route, route, Instant::now() + DEADLINE).await?;
    if amend == Amend::Strict && unusable(&outcome) {
        return Err(unsupported());
    }
    if !outcome.input["candidates"]
        .as_array()
        .is_some_and(|list| list.iter().any(|id| id == asked.executor))
    {
        return Err(CoreError::new(
            Code::NotAllowed,
            "Policy excluded the selected session executor",
        ));
    }
    Ok(placement)
}

fn unsupported() -> CoreError {
    CoreError::new(
        Code::NotAllowed,
        "Policy amendment is unsupported for this session",
    )
}

/// The plugin hook refuses an amendment no caller may take (another executor, a checkout shared
/// again) before it gets here. An open gate then only notes it, and its note names the amendment.
fn unusable(outcome: &PolicyOutcome) -> bool {
    outcome.warnings.iter().any(|note| {
        let note = note.to_lowercase();
        note.contains("amendment") || note.contains("candidate exclusion")
    })
}

fn decide(
    input: &Value,
    outcome: &PolicyOutcome,
    closed: bool,
    amend: Amend,
) -> Result<String, CoreError> {
    let asked = input["placement"].as_str().unwrap_or_default().to_owned();
    let same = |key: &str| outcome.input[key] == input[key];
    let placed = outcome.input["placement"].as_str().unwrap_or_default();
    let fits = same("kind")
        && same("requestedExecutor")
        && (placed == asked || (amend == Amend::Placement && placed == "new"));
    if amend == Amend::Strict && (!fits || unusable(outcome)) {
        return Err(unsupported());
    }
    if fits {
        return Ok(placed.to_owned());
    }
    if closed {
        return Err(CoreError::new(Code::NotAllowed, "Policy decision failed"));
    }
    Ok(asked)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn outcome(change: Value, warnings: &[&str]) -> (Value, PolicyOutcome) {
        let input = json!({"goal": "g", "repo": "/r", "kind": null,
            "requestedExecutor": "codex", "placement": "current"});
        let mut amended = input.clone();
        for (key, value) in change.as_object().unwrap() {
            amended[key] = value.clone();
        }
        (
            input,
            PolicyOutcome {
                input: amended,
                policies: 1,
                warnings: warnings.iter().map(|w| (*w).to_owned()).collect(),
            },
        )
    }

    #[test]
    fn only_a_new_conversation_may_be_moved_and_other_amendments_fail_the_decision() {
        let run = |change: Value, closed: bool, amend: Amend| {
            let (input, outcome) = outcome(change, &[]);
            decide(&input, &outcome, closed, amend).map_err(|e| e.message)
        };
        let failed = Err("Policy decision failed".to_owned());
        let unsupported = Err("Policy amendment is unsupported for this session".to_owned());
        for closed in [false, true] {
            assert_eq!(
                run(json!({}), closed, Amend::None),
                Ok("current".to_owned())
            );
            assert_eq!(
                run(json!({"placement": "new"}), closed, Amend::Placement),
                Ok("new".to_owned())
            );
            for change in [json!({"kind": "tests"}), json!({"placement": "new"})] {
                assert_eq!(run(change, closed, Amend::Strict), unsupported);
            }
        }
        for change in [json!({"kind": "tests"}), json!({"placement": "new"})] {
            assert_eq!(run(change.clone(), true, Amend::None), failed);
            // An open policy that asks for what the session cannot take changes nothing.
            assert_eq!(run(change, false, Amend::None), Ok("current".to_owned()));
        }
    }

    #[test]
    fn a_strict_session_refuses_an_amendment_the_open_gate_only_noted() {
        for note in [
            "Policy decision failed and was ignored in open mode (Executor amendments are refused: the host chooses the executor)",
            "Policy decision failed and was ignored in open mode (Unknown candidate exclusion)",
        ] {
            let (input, noted) = outcome(json!({}), &[note]);
            assert!(decide(&input, &noted, false, Amend::Strict).is_err());
            assert!(decide(&input, &noted, false, Amend::None).is_ok());
        }
        let (input, late) = outcome(json!({}), &["policy plugin x is unavailable"]);
        assert!(decide(&input, &late, false, Amend::Strict).is_ok());
    }
}
