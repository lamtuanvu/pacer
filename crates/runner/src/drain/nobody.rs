//! A plain task that finds no runner on its first look ends, as a TypeScript runner ends it
//! (the end of `runTaskOnce` and the refusals under its slots lock, `src/tasks/runner.ts`): the
//! task says why each runner was left out instead of waiting with no reason. A task that already
//! waits keeps waiting (`refreshCapacityWait`), and managed work never comes here: its waits,
//! a person's strict root included, are `reserve::no_candidate`'s.
use super::{
    decide::{Routed, apply_route_decision},
    epoch::Epoch,
    hold::{self, Written},
    host::DrainError,
};
use pacer_foundation::Ctx;
use pacer_lifecycle::AdmissionState;
use serde_json::{Value, json};

pub(super) struct Nobody<'a> {
    pub ctx: &'a Ctx,
    pub epoch: &'a Epoch,
    pub task: &'a Value,
    pub routed: &'a Routed,
    pub permitted: &'a [String],
    /// `executorExclusion` for a permitted runner.
    pub guard: &'a dyn Fn(&str) -> Option<String>,
    /// The route policy plugins that were asked, named for the runners they removed.
    pub plugins: &'a [String],
    /// The task had no wait yet: a TypeScript runner would have started for it at once.
    pub fresh: bool,
}

/// `REQUESTED_EXECUTOR_BUDGET_REFUSAL`: what refuses a requested runner at once.
pub(super) fn budget_refusal(reason: &str) -> bool {
    reason.contains("Blocked by you") || reason.contains("exhausted")
}

impl Nobody<'_> {
    /// Why the requested runner was left out (`requestedUnavailable`).
    pub fn why(&self, runner: &str) -> String {
        left_out(self)
            .into_iter()
            .find(|l| l.id == runner)
            .map_or_else(|| "not in the routing list".into(), |l| l.reason)
    }

    /// The requested runner is blocked by the person or out of budget.
    pub fn refuses_request(&self) -> bool {
        self.task["requestedExecutor"]
            .as_str()
            .is_some_and(|r| budget_refusal(&self.why(r)))
    }
}

struct Left {
    id: String,
    reason: String,
    exhausted: bool,
}

/// Every runner that was left out and why, in TypeScript's order: the ranking, route policy,
/// the tool needs, then the local guards.
fn left_out(n: &Nobody<'_>) -> Vec<Left> {
    let mut out: Vec<Left> = n
        .routed
        .ranking
        .excluded
        .iter()
        .map(|e| Left {
            id: e["id"].as_str().unwrap_or_default().to_owned(),
            reason: e["reason"].as_str().unwrap_or_default().to_owned(),
            exhausted: e["reason"] == "exhausted" || e["eligibility"]["budget"] == "exhausted",
        })
        .collect();
    let plain = |id: &str, reason: String| Left {
        id: id.to_owned(),
        exhausted: reason == "exhausted",
        reason,
    };
    for id in &n.routed.candidates {
        if !n.permitted.contains(id) {
            out.push(plain(
                id,
                format!("excluded by plugin {}", n.plugins.join(", ")),
            ));
        }
    }
    if let Some(tool) = &n.routed.tool {
        for id in &n.routed.routable {
            if !tool.qualified.contains(id) {
                let needs = n.epoch.needs.join(", ");
                out.push(plain(id, format!("does not advertise {needs}")));
            }
        }
    }
    for id in n.permitted {
        if let Some(reason) = (n.guard)(id) {
            out.push(plain(id, reason));
        }
    }
    out
}

/// What happened to the task. `None`: it goes on waiting as before.
pub(super) fn settle(
    state: &mut AdmissionState,
    n: &Nobody<'_>,
) -> Result<Option<Written>, DrainError> {
    let id = n.epoch.id.as_str();
    let requested = n.task["requestedExecutor"]
        .as_str()
        .filter(|r| !r.is_empty());
    let left = left_out(n);
    let why = |r: &str| left.iter().find(|l| l.id == r).map(|l| l.reason.clone());
    let conversation = n.task["interactionMode"] == "conversation";
    if let Some(r) = requested {
        // A conversation waits for the runner the person chose (`runner.ts` `:563`).
        if conversation {
            let detail = why(r).unwrap_or_else(|| "Selected executor is unavailable".into());
            return hold::hold(state, id, n.ctx.now, &detail).map(Some);
        }
        // `holdForPlanner`: a planner turn waits for its planner, unless its budget refuses it.
        if n.task["kind"] == "orchestrate"
            && !(n.fresh && why(r).is_some_and(|reason| budget_refusal(&reason)))
        {
            let detail = format!(
                "Planner {r} is unavailable ({}); orchestrator turns run only on the run's planner",
                why(r).unwrap_or_else(|| "not eligible".into())
            );
            return hold::hold(state, id, n.ctx.now, &detail).map(Some);
        }
    }
    if !n.fresh {
        return Ok(None);
    }
    let broken = pacer_exec::broken::read_broken(&n.ctx.pacer_home, n.ctx.now as i64)
        .into_iter()
        .find(|(id, _)| {
            requested.is_none_or(|r| r == id) && left.iter().any(|l| l.id == *id)
        });
    let refused = requested.and_then(|r| {
        why(r)
            .filter(|reason| budget_refusal(reason))
            .map(|reason| (r, reason))
    });
    let mut result = json!({"status": "failed", "executor": null, "model": null, "files": "",
        "backend": "direct"});
    result["report"] = json!(if let Some((r, reason)) = &refused {
        format!("pacer runner error: requested executor \"{r}\" is unavailable ({reason})")
    } else if let Some((id, mark)) = &broken {
        result["executor"] = json!(id);
        result["brokenExecutor"] = json!(id);
        result["brokenReason"] = json!(mark.reason);
        format!("executor not working: {}", mark.reason)
    } else {
        if left.iter().any(|l| l.exhausted) {
            result["status"] = json!("limit");
        }
        match requested {
            Some(r) => format!(
                "requested executor \"{r}\" is unavailable ({})",
                why(r).unwrap_or_else(|| "not in the routing list".into())
            ),
            None => {
                let list = left
                    .iter()
                    .map(|l| format!("{}: {}", l.id, l.reason))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "no executor available ({})",
                    if list.is_empty() {
                        "none configured"
                    } else {
                        &list
                    }
                )
            }
        }
    });
    let status = result["status"].clone();
    hold::refuse(state, id, Some(n.epoch.rev), n.ctx.now, result, |t| {
        t["state"] = status;
        if let Some(tool) = &n.routed.tool {
            apply_route_decision(t, tool, None);
        }
    })
    .map(Some)
}
