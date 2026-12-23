//! The routing decision for one queued task (`drain.ts` `decide`): who may run it, in what
//! order, and the slot choice that follows. Nothing here writes; the caller commits the
//! outcome only while the inputs it read still hold.
use super::hold::failed_result;
use pacer_engine::balance::balance_by_load;
use pacer_routing::{
    capacity::{Block, SlotUse, slot_block, slot_limit},
    machine::Signals,
    needs::{ToolRoute, no_executor_report, pins_request, route_by_runner_tools},
    project::{Selection, require_project_executor},
    route::{RankRequest, Ranking, fallback_tier, rank},
    runner::resolve_runner,
    support::{HostRunner, mark_unsupported},
};
use serde_json::{Map, Value, json};

/// Why a task cannot run at all (R33): it fails and leaves the queue.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Refusal {
    pub result: Value,
    /// The tool decision to record on a step task.
    pub tool: Option<ToolRoute>,
}

/// Who may run the task before the policy gate and the slots: the ranking, and the candidates
/// that survived the tool needs and a pinned request.
pub(super) struct Routed {
    pub ranking: Ranking,
    pub statuses: Map<String, Value>,
    pub candidates: Vec<String>,
    /// The whole ranking, before the tool needs, the request and the filter narrow it
    /// (`routableCandidates`): what a person's root is judged on.
    pub routable: Vec<String>,
    pub tool: Option<ToolRoute>,
    /// The requested runner is a preference: `candidates` holds every runner that could take the
    /// task when it cannot (`requested`, `src/tasks/runner.ts`).
    pub prefers: bool,
}

pub(super) struct Inputs<'a> {
    pub task: &'a Value,
    pub strategy: &'a Value,
    pub selection: Option<&'a Selection>,
    pub providers: &'a [Value],
    pub kind: Option<&'a str>,
    pub needs: &'a [String],
    pub allow_delegation: bool,
    /// The first look at a plain task that has no session to keep: another runner may take it
    /// when the requested one is unavailable (`executorFallback`).
    pub may_fall_back: bool,
    pub hosts: &'a dyn HostRunner,
    /// The `filterExecutors` hook over the candidates a pinned request does not already fix.
    pub filter: &'a dyn Fn(&[String]) -> Vec<String>,
}

/// R33 and the ranking: the project allowlist, a removed requested executor, the tool needs,
/// then the engine's order with this build's exclusions.
pub(super) fn route(input: &Inputs<'_>) -> Result<Routed, Refusal> {
    let request = input.task["requestedExecutor"]
        .as_str()
        .filter(|s| !s.is_empty());
    if let Err(error) = require_project_executor(input.selection, request) {
        return Err(Refusal {
            result: failed_result(None, &error.message, None),
            tool: None,
        });
    }
    if let Some(id) = request
        && resolve_runner(input.strategy, id).is_none()
    {
        return Err(Refusal {
            result: failed_result(
                Some(id),
                &format!("{id} was removed while the task waited"),
                None,
            ),
            tool: None,
        });
    }
    let mut providers = input.providers.to_vec();
    mark_unsupported(input.strategy, &mut providers, input.hosts);
    let statuses: Map<String, Value> = providers
        .iter()
        .filter_map(|p| Some((p["id"].as_str()?.to_owned(), p.clone())))
        .collect();
    let default_dispatch = pacer_config::strategy::default_dispatch_config();
    let dispatch = match &input.strategy["dispatch"] {
        Value::Null => &default_dispatch,
        config => config,
    };
    let tier = fallback_tier(
        input.task["difficulty"].as_str(),
        &dispatch["tierTargets"],
        None,
    );
    let conversation = input.task["interactionMode"] == "conversation";
    let ranking = rank(&RankRequest {
        strategy: input.strategy,
        statuses: &statuses,
        kind: input.kind,
        selection: input.selection,
        include_planner: input.allow_delegation
            || conversation
            || input.task["kind"] == "orchestrate",
        target_tier: tier,
        conversation: request.filter(|_| conversation),
    });
    let mut ranked = ranking;
    let mut candidates = ranked.ranked_ids();
    let routable = candidates.clone();
    let tool =
        (!input.needs.is_empty()).then(|| route_by_runner_tools(input.needs, input.strategy));
    let mut qualified: Option<Vec<String>> = None;
    if let Some(tool) = &tool {
        if tool.qualified.is_empty() {
            return Err(Refusal {
                result: failed_result(None, &no_executor_report(Some(tool)), None),
                tool: Some(tool.clone()),
            });
        }
        candidates.retain(|id| tool.qualified.contains(id));
        ranked.ranked.retain(|e| {
            e["id"]
                .as_str()
                .is_some_and(|id| tool.qualified.iter().any(|q| q == id))
        });
        qualified = Some(tool.qualified.clone());
    }
    let prefers = input.may_fall_back && request.is_some();
    if prefers {
        // The request is not filtered; a runner that stands in for it is.
        if !request.is_some_and(|r| candidates.iter().any(|c| c == r)) {
            let kept = (input.filter)(&candidates);
            candidates.retain(|c| kept.contains(c));
        }
    } else if (input.task["kind"] == "orchestrate" || pins_request(request, qualified.as_deref()))
        && let Some(id) = request
    {
        candidates.retain(|c| c == id);
    } else {
        let kept = (input.filter)(&candidates);
        candidates.retain(|c| kept.contains(c));
    }
    Ok(Routed {
        ranking: ranked,
        statuses,
        candidates,
        routable,
        tool,
        prefers,
    })
}

/// DROP4: a project names executors and none is left.
pub(super) fn no_project_executor(ranking: &Ranking) -> Value {
    let reasons = ranking
        .excluded
        .iter()
        .map(|e| {
            format!(
                "{}: {}",
                e["id"].as_str().unwrap_or(""),
                e["reason"].as_str().unwrap_or("")
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let reasons = if reasons.is_empty() {
        "no choices passed the routing filter".to_owned()
    } else {
        reasons
    };
    failed_result(
        None,
        &format!("no project executor available ({reasons})"),
        Some("no_project_executor"),
    )
}

/// What the slots allow.
#[derive(Debug, PartialEq)]
pub(super) enum Pick {
    Executor(String),
    /// Nothing can start: the block that explains the wait (None when nothing capacity-related
    /// holds the task, for example every executor is excluded).
    Wait(Option<Block>),
}

pub(super) struct SlotInputs<'a> {
    pub strategy: &'a Value,
    pub routed: &'a Routed,
    pub permitted: &'a [String],
    pub use_: &'a SlotUse,
    pub signals: &'a Signals,
    pub requested: bool,
    pub has_work: bool,
    pub excluded: &'a dyn Fn(&str) -> Option<String>,
}

/// R32: the first permitted candidate that is neither excluded nor slot-blocked.
pub(super) fn pick(input: &SlotInputs<'_>) -> Pick {
    let strategy = input.strategy;
    // The engine owns a managed task's order; only the rest is rebalanced by load.
    let mut candidates: Vec<String> =
        if strategy["pacing"]["balance"] == "least-loaded" && !input.has_work {
            let mut ranked = Vec::new();
            let mut rest = Vec::new();
            for id in input.permitted {
                match input
                    .routed
                    .ranking
                    .ranked
                    .iter()
                    .find(|e| e["id"].as_str() == Some(id))
                {
                    Some(entry) => ranked.push(entry.clone()),
                    None => rest.push(id.clone()),
                }
            }
            balance_by_load(
                &ranked,
                strategy,
                &input.use_.to_json(),
                &Value::Object(input.routed.statuses.clone()),
                |id| slot_limit(strategy, id).executor,
            )
            .iter()
            .filter_map(|e| e["id"].as_str().map(str::to_owned))
            .chain(rest)
            .collect()
        } else {
            input.permitted.to_vec()
        };
    let head = input.routed.ranking.ranked.first();
    let tier_head = head
        .filter(|h| {
            !input.requested
                && !input.has_work
                && pacer_routing::runner::truthy(&h["tierFallback"])
                && h["id"].as_str().is_some_and(|id| {
                    candidates.iter().any(|c| c == id) && (input.excluded)(id).is_none()
                })
        })
        .and_then(|h| h["id"].as_str().map(str::to_owned));
    if let Some(id) = &tier_head {
        candidates = vec![id.clone()];
    }
    let blocked = |id: &str| slot_block(strategy, id, input.use_, Some(input.signals));
    if let Some(id) = candidates
        .iter()
        .find(|id| (input.excluded)(id).is_none() && blocked(id).is_none())
    {
        return Pick::Executor(id.clone());
    }
    let target = tier_head.or_else(|| {
        input
            .permitted
            .iter()
            .find(|id| (input.excluded)(id).is_none())
            .cloned()
    });
    Pick::Wait(target.and_then(|id| blocked(&id)))
}

/// `applyRouteDecision`: the tool decision recorded on a step task, and the goal's unverified
/// sentence kept in step with it.
pub(super) fn apply_route_decision(task: &mut Value, tool: &ToolRoute, chosen: Option<&str>) {
    if task["toolRoute"].is_null() {
        return;
    }
    let missing: Vec<String> = if tool.qualified.is_empty() {
        tool.missing.clone()
    } else {
        Vec::new()
    };
    task["toolRoute"]["qualified"] = json!(tool.qualified);
    task["toolRoute"]["missing"] = json!(missing);
    task["toolRoute"]["chosen"] = chosen.map_or(Value::Null, |c| json!(c));
    task["toolRoute"]["why"] = json!(tool.why);
    if let Some(goal) = task["brief"]["goal"].as_str() {
        let next = goal_for_tool_decision(goal, &missing, &tool.why);
        task["brief"]["goal"] = json!(next);
    }
}

const NOTE_START: &str = "\n\nNo executor advertises ";
const NOTE_END: &str = "; report those surfaces as unverified.";

/// `goalForToolDecision`: the person's prompt, plus the unverified sentence only while a need is
/// missing. The sentence is the trailing host note; it is stripped and rewritten.
pub(super) fn goal_for_tool_decision(goal: &str, missing: &[String], why: &str) -> String {
    let base = match goal.rfind(NOTE_START) {
        Some(at)
            if goal.ends_with(NOTE_END)
                && !goal[at + NOTE_START.len()..goal.len() - NOTE_END.len()]
                    .contains(['\n', ';'])
                && goal.len() - NOTE_END.len() > at + NOTE_START.len() =>
        {
            &goal[..at]
        }
        _ => goal,
    };
    if missing.is_empty() {
        base.to_owned()
    } else {
        format!("{base}\n\n{why}")
    }
}
