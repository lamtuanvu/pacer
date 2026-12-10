//! The permitted-runner and slot part of `validateProgress` in `delegateChild`
//! (`src/core/work.ts`): a delegated child is refused when no runner it may use has a free slot.
//! The root and ancestor concurrency checks stay with the caller, which holds the work graph.
#![allow(clippy::result_large_err)]
use pacer_dispatch::{meets_requirements, model_inventory};
use pacer_engine::executors_for;
use pacer_foundation::api::{Code, CoreError};
use pacer_lifecycle::{resolve_runner, slot_limit, slot_use};
use serde_json::Value;

/// `slotBlock(strategy, id, use)` for a local runner.
fn slot_blocked(strategy: &Value, id: &str, use_: &Value) -> bool {
    let id = resolve_runner(strategy, id)
        .and_then(|r| r["id"].as_str())
        .unwrap_or(id);
    let limit = slot_limit(strategy, id);
    let used = use_["byExecutor"][id].as_u64().unwrap_or(0) as usize;
    if used >= limit.executor {
        return true;
    }
    let local = use_["local"].as_u64().unwrap_or(0) as usize;
    limit.local.is_some_and(|max| local >= max)
}

/// Whether some runner passes the project and kind route, the executor pin, the host exclusions,
/// the planner rule, the model policy and has a free slot. `selection` is the project's
/// `project_selection`; `exclusions` maps runner ids to a refusal reason; `slot_tasks` are the
/// `running` and `needs_input` tasks.
pub fn child_can_progress(
    strategy: &Value,
    selection: Option<&Value>,
    exclusions: &Value,
    options: &Value,
    executor: Option<&str>,
    slot_tasks: &[Value],
    now: f64,
) -> Result<(), CoreError> {
    let route: Vec<String> = match selection.and_then(|s| s["executors"].as_array()) {
        Some(ids) => ids
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        None => executors_for(strategy, &options["kind"]),
    };
    let pinned = executor.map(|id| {
        resolve_runner(strategy, id)
            .and_then(|r| r["id"].as_str())
            .unwrap_or(id)
            .to_owned()
    });
    let models = model_inventory(strategy, &[], now);
    let requirements = &options["requirements"];
    let pinned_model = options["model"].as_str().filter(|m| !m.is_empty());
    let delegates = options["allowDelegation"] == true;
    let planner = &strategy["planner"];
    let use_ = slot_use(slot_tasks);
    let permitted = strategy["runners"]
        .as_object()
        .into_iter()
        .flat_map(|runners| runners.values())
        .filter(|runner| {
            let Some(id) = runner["id"].as_str() else {
                return false;
            };
            runner["enabled"] != false
                && route.iter().any(|r| r == id)
                && pinned.as_deref().is_none_or(|p| p == id)
                && exclusions[id].as_str().is_none_or(str::is_empty)
                && (delegates
                    || runner["agent"] != planner["agent"]
                    || runner["account"] != planner["account"])
                && models.iter().any(|model| {
                    model.get("runner").and_then(Value::as_str) == Some(id)
                        && meets_requirements(model, requirements)
                        && pinned_model.is_none_or(|pin| {
                            model.get("binding").is_some_and(|b| {
                                b["kind"] == "exact" && b["id"].as_str() == Some(pin)
                            })
                        })
                })
        });
    for runner in permitted {
        let id = runner["id"].as_str().unwrap_or_default();
        if !slot_blocked(strategy, id, &use_) {
            return Ok(());
        }
    }
    Err(CoreError::new(
        Code::NotAllowed,
        "Child cannot make progress with the available executor slots and model policy; increase capacity or use another executor",
    ))
}
