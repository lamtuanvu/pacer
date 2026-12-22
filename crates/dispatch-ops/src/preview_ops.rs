//! Native `dispatch.preview` and `dispatch.explain` for ladder engines (`previewDispatch` in
//! `src/core/dispatch.ts`, `explainDispatch` in `src/core/dispatch-explain.ts` and
//! `explainRankedDispatch`). Core keeps three reads, which the [`Bridge`] fetches: the
//! cache-only usage-broker status parts, the local guardrails with the classifier check
//! (`dispatch.executor-guards`), and native-control enforcement
//! (`dispatch.enforcement-exclusions`), whose version probes and certificate fingerprints
//! only TypeScript computes. A plugin decision engine is asked through
//! [`crate::engine_plugin`] with the core off; with the core on it forwards ([`stays_forwarded`]).
#![allow(clippy::result_large_err)]
use pacer_config::{
    strategy::{default_dispatch_config, display_name, load_strategy},
    strategy_write::{DraftPreview, preview_draft},
};
use pacer_dispatch::{
    Explain, LadderPreview, Ranked, ReadOnlyStore, apply_learned_fit, build_candidates,
    build_explanation, decision_hash, exclusion_reason, explain_ranked, model_inventory, reason,
    status_observations, stored_observations, target_tier,
};
use pacer_engine::{
    balance::balance_by_load, conversation_fallback, pause::read_pause, rank_executors,
    usage_broker,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_lifecycle::{
    TASK_KINDS, files_search::executor_session, project_selection, read_project_strategies,
    resolve_runner, slot_limit, slot_use,
};
use pacer_routing::classifier_config::classifier_problems;
use pacer_routing::support::{LocalHost, mark_unsupported};
use pacer_routing::{
    classifier::default_adapters,
    classify::{Config, Decision},
};
use pacer_store::TaskFilter;
use serde_json::{Map, Value, json};

use crate::dispatch_ops::authorize;
use crate::engine_plugin::decide;
use crate::planning_ops::{now, open};
use crate::policy::{internal, policy_error, policy_repo, policy_repo_read_only};
use crate::preview_input::validate;

type Object = Map<String, Value>;

/// Core's reads for a preview. Replies are checked here; transport errors pass through.
pub trait Bridge: Send {
    /// Usage-broker parts (`src/api/status-broker-bridge.ts`).
    fn status(&mut self, params: Value) -> OpFuture<'_>;
    /// Dispatch parts, answered natively by `pacer_dispatch_ops::guards::native_parts`.
    fn parts(&mut self, params: Value) -> OpFuture<'_>;
}

pub fn needs_dispatch_parts(op: &str) -> bool {
    matches!(op, "dispatch.preview" | "dispatch.explain")
}

pub fn preview_stub(_: &Ctx, _: Value) -> OpFuture<'_> {
    Box::pin(async {
        Err(CoreError::new(
            Code::Unavailable,
            "dispatch previews require the dispatch parts bridge",
        ))
    })
}

const MAX_SAFE: u64 = 9_007_199_254_740_991;

fn chars(value: &Value, min: usize, max: usize) -> bool {
    value
        .as_str()
        .is_some_and(|s| (min..=max).contains(&s.chars().count()))
}

fn one_of(value: &Value, options: &[&str]) -> bool {
    value.as_str().is_some_and(|s| options.contains(&s))
}

fn names(value: &Value, max: usize) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.len() <= max && items.iter().all(|n| chars(n, 1, 256)))
}

/// `requirementsSchema`, in its key order.
pub(crate) fn requirements(value: &Value) -> Option<Value> {
    let given = value.as_object()?;
    let out: Object = ["minTier", "tools", "context"]
        .iter()
        .filter_map(|k| Some(((*k).to_owned(), given.get(*k)?.clone())))
        .collect();
    let valid = out.len() == given.len()
        && out
            .get("minTier")
            .is_none_or(|t| one_of(t, &["small", "medium", "frontier"]))
        && out.get("tools").is_none_or(Value::is_boolean)
        && out
            .get("context")
            .is_none_or(|c| c.as_u64().is_some_and(|c| (1..=MAX_SAFE).contains(&c)));
    valid.then_some(Value::Object(out))
}

/// `preferencesSchema` with its defaults.
pub(crate) fn preferences(value: &Value) -> Option<Value> {
    let given = value.as_object()?;
    let models = given.get("models").cloned().unwrap_or(json!([]));
    let strengths = given.get("strengths").cloned().unwrap_or(json!([]));
    let valid = given.keys().all(|k| k == "models" || k == "strengths")
        && names(&models, 256)
        && names(&strengths, 64);
    valid.then(|| json!({"models": models, "strengths": strengths}))
}

/// `strategyDraft`, without the keys zod would strip. Rust's serialization may differ from
/// `JSON.stringify` in length, so drafts near the 64 KiB limit forward.
fn draft(value: &Value) -> bool {
    let Some(draft) = value.as_object() else {
        return false;
    };
    let fields = draft.iter().all(|(key, v)| match key.as_str() {
        "from" => chars(v, 1, 128),
        "set" => v
            .as_object()
            .is_some_and(|set| set.keys().all(|k| k.chars().count() <= 256)),
        "unset" => v
            .as_array()
            .is_some_and(|keys| keys.len() <= 256 && keys.iter().all(|k| chars(k, 0, 256))),
        "description" => chars(v, 0, 1000),
        _ => false,
    });
    fields
        && draft.contains_key("from")
        && serde_json::to_string(value).is_ok_and(|text| text.encode_utf16().count() <= 60_000)
}

/// The input as zod parses it, with its defaults, or `None` where Rust might not agree with
/// zod: such input forwards, so TypeScript reports the issues.
fn parse(op: &str, params: &Value) -> Option<Object> {
    let explain = op == "dispatch.explain";
    let mut input = match params {
        Value::Null => Object::new(),
        Value::Object(map) => map.clone(),
        _ => return None,
    };
    let goal = if explain { 20_000 } else { 8_000 };
    let fields = input.iter().all(|(key, v)| match key.as_str() {
        "repo" => chars(v, 1, 4096),
        "goal" => chars(v, 1, goal),
        "kind" | "model" => chars(v, 1, 256),
        "requirements" | "preferences" => true,
        "delegationEnforcement" => one_of(v, &["strict", "cooperative"]),
        "executor" if explain => chars(v, 1, 128),
        "difficulty" if explain => one_of(v, &["simple", "standard", "complex"]),
        "via" if explain => one_of(v, &["dispatch", "delegate"]),
        "interactionMode" if explain => one_of(v, &["delegated", "conversation"]),
        "allowDelegation" if explain => v.is_boolean(),
        "strategyDraft" if explain => draft(v),
        _ => false,
    });
    if !fields || !input.contains_key("repo") || !input.contains_key("goal") {
        return None;
    }
    let requirements = input
        .get("requirements")
        .map_or(Some(json!({})), requirements)?;
    let preferences = input
        .get("preferences")
        .map_or(Some(json!({"models": [], "strengths": []})), preferences)?;
    input.insert("requirements".into(), requirements);
    input.insert("preferences".into(), preferences);
    if explain && !input.contains_key("via") {
        input.insert("via".into(), json!("delegate"));
    }
    Some(input)
}

fn text<'a>(input: &'a Object, key: &str) -> Option<&'a str> {
    input.get(key).and_then(Value::as_str)
}

/// The strategy the request reads: the validated draft, or the active strategy.
/// `Err` carries the native draft error.
fn strategy_of(ctx: &Ctx, input: &Object) -> Option<Result<Value, CoreError>> {
    let Some(draft) = input.get("strategyDraft") else {
        return load_strategy(&ctx.pacer_home).ok().map(Ok);
    };
    match preview_draft(&ctx.pacer_home, draft) {
        DraftPreview::Valid { strategy, .. } => Some(Ok(strategy)),
        DraftPreview::Invalid { problems, .. } => Some(Err(CoreError::new(
            Code::InvalidInput,
            "Invalid strategy draft",
        )
        .hint(problems.join("; ")))),
        DraftPreview::Unreadable => None,
    }
}

/// The one input of these operations that still goes to the TypeScript core, and only with the
/// core on: a plugin decision engine (`dispatch.engine: plugin:*`) for `dispatch.preview` and a
/// `via: dispatch` `dispatch.explain`. With the core on only the core's plugin host runs one
/// (`docs/testing/s1-divergences.md`, S1-X1); with the core off the native plugin registry does
/// ([`crate::engine_plugin`]). Every other input is answered here with the core on or off.
pub fn stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    if pacer_foundation::core_off::is_off() || !needs_dispatch_parts(op) {
        return false;
    }
    let Some(input) = parse(op, params) else {
        return false;
    };
    let ranked = op == "dispatch.explain" && text(&input, "via") == Some("delegate");
    !ranked
        && matches!(
            strategy_of(ctx, &input),
            Some(Ok(strategy)) if strategy["dispatch"]["engine"]
                .as_str()
                .is_some_and(|engine| engine.starts_with("plugin:"))
        )
}

/// `slotUse(tasks, ctx)`: tasks that hold a slot plus the open agent sessions, which hold one
/// each (`addAgentSessionSlots`).
fn slot_use_with_sessions(ctx: &Ctx, tasks: &[Value]) -> Value {
    pacer_sessions::agents::add_agent_session_slots(ctx, slot_use(tasks), None)
}

/// Status providers by id.
fn by_id(status: &Value) -> Object {
    let providers = status["providers"].as_array().into_iter().flatten();
    providers
        .map(|p| (p["id"].as_str().unwrap_or_default().to_owned(), p.clone()))
        .collect()
}

fn invalid_reply(what: &str) -> CoreError {
    CoreError::new(Code::Unavailable, format!("invalid {what} response"))
}

fn info(code: &str, facts: Value, subject: Option<&str>) -> Value {
    reason(code, "info", facts, subject, None)
}

fn ids(entries: &Value) -> Vec<String> {
    entries
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["id"].as_str().map(str::to_owned))
        .collect()
}

/// What the request shares across both modes.
struct Request<'a> {
    input: &'a Object,
    strategy: &'a Value,
    /// The `strategyDraft` the bridge reads the strategy from.
    draft: Option<&'a Value>,
    now: f64,
    /// `resolveTaskDispatch`: the preview of one managed task, bound to its record.
    bound: Option<&'a Bound<'a>>,
}

/// A managed task's own resolve (`resolveTaskDispatch` in `src/dispatch/runtime.ts`): the status
/// the caller holds, the task's enforcement mode, the candidates it already tried and the
/// runners route admission removed.
pub struct Bound<'a> {
    pub task_id: &'a str,
    pub status: Value,
    pub strict: bool,
    pub tried: &'a [String],
    pub excluded_runners: &'a [String],
}

impl Request<'_> {
    fn with_draft(&self, mut params: Value) -> Value {
        if let Some(draft) = self.draft {
            params["draft"] = draft.clone();
        }
        params
    }

    /// `computeStatus({...ctx, readOnly: true}, strategy, {cacheOnly: true})`.
    ///
    /// `planner_sign_in` is `includePlannerSignIn`: a conversation explanation recomputes the
    /// planner's sign-in too (dispatch-explain-ranked.ts).
    async fn status(
        &self,
        ctx: &Ctx,
        bridge: &mut dyn Bridge,
        planner_sign_in: bool,
    ) -> Result<Value, CoreError> {
        let mut params = json!({"cacheOnly": true});
        if planner_sign_in {
            params["includePlannerSignIn"] = json!(true);
        }
        let parts = bridge.status(self.with_draft(params)).await?;
        let parts = match self.draft {
            Some(_) => parts
                .get("draft")
                .cloned()
                .ok_or_else(|| invalid_reply("usage broker"))?,
            None => parts,
        };
        let mut status = usage_broker::routing_status(ctx, self.strategy, &parts);
        if let Some(providers) = status["providers"].as_array_mut() {
            mark_unsupported(self.strategy, providers, &LocalHost);
        }
        Ok(status)
    }

    /// `executorExclusion` for each runner, and whether the classifier is configured.
    async fn guards(
        &self,
        runners: &[String],
        bridge: &mut dyn Bridge,
    ) -> Result<(Vec<Option<String>>, bool), CoreError> {
        let params = json!({"kind": "dispatch.executor-guards", "runners": runners});
        let reply = bridge.parts(self.with_draft(params)).await?;
        let guards = reply["guards"]
            .as_array()
            .filter(|g| g.len() == runners.len());
        let hooks = reply["admissionHooks"].as_bool();
        let (Some(guards), Some(hooks)) = (guards, hooks) else {
            return Err(invalid_reply("dispatch parts"));
        };
        let guards = guards
            .iter()
            .zip(runners)
            .map(|(guard, runner)| match &guard["reason"] {
                _ if guard["runner"] != runner.as_str() => None,
                Value::Null => Some(None),
                Value::String(text) => Some(Some(text.clone())),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| invalid_reply("dispatch parts"))?;
        Ok((guards, hooks))
    }

    /// `enforcementExclusion` (`cached: false`) or `enforcementExclusionCached` for each
    /// runner: `(reason, unverified agent)`.
    async fn enforcement(
        &self,
        repo: &str,
        runners: &[String],
        cached: bool,
        bridge: &mut dyn Bridge,
    ) -> Result<Vec<(Option<String>, Option<String>)>, CoreError> {
        if runners.is_empty() {
            return Ok(Vec::new());
        }
        let params = json!({"kind": "dispatch.enforcement-exclusions", "repo": repo,
            "runners": runners, "cached": cached});
        let reply = bridge.parts(self.with_draft(params)).await?;
        let text = |value: &Value| match value {
            Value::Null => Some(None),
            Value::String(text) => Some(Some(text.clone())),
            _ => None,
        };
        reply
            .as_array()
            .filter(|rows| rows.len() == runners.len())
            .and_then(|rows| {
                rows.iter()
                    .zip(runners)
                    .map(|(row, runner)| {
                        let pair = (text(&row["reason"])?, text(&row["unverified"])?);
                        (row["runner"] == runner.as_str()).then_some(pair)
                    })
                    .collect::<Option<Vec<_>>>()
            })
            .ok_or_else(|| invalid_reply("dispatch parts"))
    }

    /// `rankExecutors(kind, strategy, byId, selection && {...}, {includePlanner, targetTier})`.
    fn rank(
        &self,
        status: &Value,
        selection: Option<&Value>,
        include_planner: bool,
        target_tier: Option<&str>,
    ) -> Value {
        rank_executors(&self.rank_input(status, selection, include_planner, target_tier))
    }

    /// `rankExecutors` then, for a conversation without a project selection,
    /// `conversationFallback` for the executor the caller asked for.
    fn rank_conversation(
        &self,
        status: &Value,
        selection: Option<&Value>,
        target_tier: Option<&str>,
        requested: Option<&str>,
    ) -> Value {
        let mut input = self.rank_input(status, selection, true, target_tier);
        let mut ranking = rank_executors(&input);
        if selection.is_none() {
            input["requested"] = requested.map_or(Value::Null, Value::from);
            conversation_fallback(&mut ranking, &input);
        }
        ranking
    }

    fn rank_input(
        &self,
        status: &Value,
        selection: Option<&Value>,
        include_planner: bool,
        target_tier: Option<&str>,
    ) -> Value {
        let mut input = json!({
            "strategy": self.strategy,
            "statuses": by_id(status),
            "selection": selection.map_or(Value::Null, |s| {
                json!({"executors": s["executors"], "order": "configured"})
            }),
            "kind": self.input.get("kind").cloned().unwrap_or(Value::Null),
            "includePlanner": include_planner,
        });
        if let Some(tier) = target_tier {
            input["targetTier"] = json!(tier);
        }
        input
    }
}

/// `slotBlock(strategy, id, use)` for a local runner.
fn slot_block(strategy: &Value, id: &str, use_: &Value) -> Option<String> {
    let runner = resolve_runner(strategy, id);
    let id = runner.and_then(|r| r["id"].as_str()).unwrap_or(id);
    let limit = slot_limit(strategy, id);
    let used = use_["byExecutor"][id].as_u64().unwrap_or(0) as usize;
    if used >= limit.executor {
        return Some(format!(
            "{} busy ({used}/{})",
            display_name(id),
            limit.executor
        ));
    }
    let local = use_["local"].as_u64().unwrap_or(0) as usize;
    limit
        .local
        .filter(|max| local >= *max)
        .map(|max| format!("this machine busy ({local}/{max})"))
}

/// `fallbackTier` in `src/dispatch/tier-select.ts`: the planner tier fallback guards
/// only complex tasks or an explicit `minTier`.
fn fallback_tier<'a>(
    difficulty: &str,
    targets: &'a Value,
    min_tier: Option<&'a str>,
) -> Option<&'a str> {
    if difficulty == "complex" || min_tier.is_some() {
        target_tier(difficulty, targets, min_tier)
    } else {
        None
    }
}

/// `previewDispatch`'s read-only outputs (`ReadOnlyDispatch`).
/// The store is owned: a borrowed connection would make the operation's future not `Send`.
struct ReadOnly {
    store: ReadOnlyStore,
    exclusions: Vec<(String, Value)>,
    uncertainty: Vec<Value>,
    admission_hooks: bool,
    /// The plugin engine the strategy names: a read-only preview never starts it, so the ladder runs.
    engine_not_running: Option<String>,
}

/// `previewDispatch(ctx, input, deps)` for the ladder engine; with `ro`, its read-only form.
/// Returns the preview and the status it ranked.
async fn preview(
    ctx: &Ctx,
    r: &Request<'_>,
    bridge: &mut dyn Bridge,
    mut ro: Option<&mut ReadOnly>,
    difficulty: &str,
    include_planner: bool,
) -> Result<(Value, Value), CoreError> {
    let (strategy, input, now) = (r.strategy, r.input, r.now);
    let config = match &strategy["dispatch"] {
        Value::Null => default_dispatch_config(),
        config => config.clone(),
    };
    let projects = read_project_strategies(&ctx.pacer_home).map_err(policy_error)?;
    let path = text(input, "repo").unwrap_or_default();
    let repo = match ro {
        Some(_) => policy_repo_read_only(ctx, path, &projects)?,
        None => policy_repo(ctx, path, &projects)?,
    };
    let key = repo["key"].as_str().unwrap_or_default();
    let selection = project_selection(strategy, key, &projects);
    let status = match r.bound {
        Some(bound) => bound.status.clone(),
        None => r.status(ctx, bridge, false).await?,
    };
    let min_tier = input
        .get("requirements")
        .and_then(|r| r.get("minTier"))
        .and_then(Value::as_str);
    let tier = fallback_tier(difficulty, &config["tierTargets"], min_tier);
    let ranking = r.rank(&status, selection.as_ref(), include_planner, tier);
    let mut excluded: Vec<Value> = ranking["excluded"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| json!({"id": e["id"], "reason": e["reason"]}))
        .collect();
    let mut ranked = ids(&ranking["ranked"]);
    if let Some(ro) = ro.as_deref_mut() {
        for e in ranking["excluded"].as_array().into_iter().flatten() {
            let id = e["id"].as_str().unwrap_or_default();
            let why = exclusion_reason(
                id,
                e["reason"].as_str().unwrap_or_default(),
                e.get("eligibility"),
            );
            ro.exclusions.push((id.to_owned(), why));
        }
        let (guards, hooks) = r.guards(&ranked, bridge).await?;
        ro.admission_hooks = hooks;
        let mut kept = Vec::new();
        for (id, guard) in ranked.into_iter().zip(guards) {
            match guard {
                Some(guard) => {
                    excluded.push(json!({"id": id, "reason": guard}));
                    ro.exclusions
                        .push((id.clone(), exclusion_reason(&id, &guard, None)));
                }
                None => kept.push(id),
            }
        }
        ranked = kept;
        if !ro.store.available() {
            ro.uncertainty
                .push(info("tasks_unavailable", json!({}), None));
        }
    }
    let strict = r.bound.map_or_else(
        || text(input, "delegationEnforcement") != Some("cooperative"),
        |bound| bound.strict,
    );
    let filter = TaskFilter {
        states: Some(&["running", "needs_input"]),
        all: true,
        ..Default::default()
    };
    let (tasks, stored) = match ro.as_deref() {
        Some(ro) => (ro.store.slot_tasks()?, ro.store.stored_observations(now)?),
        None => {
            let mut state = open(ctx)?;
            let tasks = state.tasks.list(&filter).map_err(internal)?;
            let db = state.tasks.connection().map_err(internal)?;
            (tasks, stored_observations(db, now).map_err(internal)?)
        }
    };
    let tasks: Vec<Value> = match r.bound {
        Some(bound) => tasks
            .into_iter()
            .filter(|t| t["id"] != bound.task_id)
            .collect(),
        None => tasks,
    };
    let use_ = slot_use_with_sessions(ctx, &tasks);
    let enforced = match strict {
        true => {
            let path = repo["path"].as_str().unwrap_or_default();
            r.enforcement(path, &ranked, ro.is_some(), bridge).await?
        }
        false => vec![(None, None); ranked.len()],
    };
    let mut allowed: Vec<String> = Vec::new();
    for (id, (enforcement, unverified)) in ranked.into_iter().zip(enforced) {
        if let (Some(ro), Some(agent)) = (ro.as_deref_mut(), unverified) {
            let facts = json!({"agent": agent});
            ro.uncertainty
                .push(info("enforcement_unverified", facts, Some(&id)));
        }
        match enforcement.or_else(|| slot_block(strategy, &id, &use_)) {
            Some(why) => {
                excluded.push(json!({"id": id, "reason": why}));
                if let Some(ro) = ro.as_deref_mut() {
                    ro.exclusions
                        .push((id.clone(), exclusion_reason(&id, &why, None)));
                }
            }
            None => allowed.push(id),
        }
    }
    let allowed_runner = |m: &Object| {
        m.get("runner")
            .and_then(Value::as_str)
            .is_some_and(|id| allowed.iter().any(|a| a == id))
    };
    let declared: Vec<Object> = model_inventory(strategy, &[], now)
        .into_iter()
        .filter(allowed_runner)
        .collect();
    let scopes: Vec<Value> = allowed
        .iter()
        .map(|id| json!({"runner": id, "account": strategy["runners"][id]["account"]}))
        .chain(declared.iter().map(|m| {
            json!({"runner": m.get("runner"), "account": m.get("account"), "binding": m.get("binding")})
        }))
        .collect();
    let mut observations = stored;
    observations.extend(status_observations(&status, &scopes, now));
    let mut task = json!({"kind": input.get("kind").cloned().unwrap_or(Value::Null),
        "difficulty": difficulty, "requirements": input["requirements"], "preferences": input["preferences"]});
    if let Some(model) = input.get("model") {
        task["model"] = model.clone();
    }
    task["provenance"] = json!("request");
    let removed = |m: &Object| {
        r.bound.is_some_and(|bound| {
            m.get("runner")
                .and_then(Value::as_str)
                .is_some_and(|id| bound.excluded_runners.iter().any(|e| e == id))
        })
    };
    let inventory: Vec<Object> = model_inventory(strategy, &observations, now)
        .into_iter()
        .filter(|m| allowed_runner(m) && !removed(m))
        .collect();
    let built = build_candidates(strategy, &task, &inventory, &observations, now);
    let observations: Vec<Value> = observations.into_iter().map(Value::Object).collect();
    let inventory_json: Vec<Value> = inventory.iter().cloned().map(Value::Object).collect();
    let project = selection
        .as_ref()
        .map_or(Value::Null, |s| s["references"].clone());
    let strategy_hash = decision_hash(
        &json!({"dispatch": config, "inventory": inventory_json, "project": project}),
    );
    let observation_revision = decision_hash(&json!(observations));
    let request_id = decision_hash(&json!({"task": task, "strategyHash": strategy_hash,
        "observationRevision": observation_revision, "now": now}));
    // F6: preview reads learned fit through the read-only view as explain does.
    let untried: Vec<_> = built
        .candidates
        .iter()
        .filter(|c| {
            !r.bound.is_some_and(|bound| {
                c.get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| bound.tried.iter().any(|t| t == id))
            })
        })
        .cloned()
        .collect();
    let learning = match ro.as_deref() {
        Some(ro) => apply_learned_fit(strategy, untried, &task, now, &ro.store)?,
        None => {
            let store = ReadOnlyStore::open(&ctx.pacer_home, false)?;
            apply_learned_fit(strategy, untried, &task, now, &store)?
        }
    };
    let timeout = config["timeoutMs"].as_f64().unwrap_or(0.0);
    let request = json!({"schemaVersion": 1, "requestId": request_id, "now": now,
        "deadline": now + timeout / 1000.0, "task": task, "candidates": learning,
        "observations": observations, "observationRevision": observation_revision,
        "strategyHash": strategy_hash, "config": config});
    if let Some(ro) = ro.as_deref_mut() {
        if config["learning"]["enabled"] == true && !ro.store.has("work_reviews") {
            ro.uncertainty
                .push(info("learning_unavailable", json!({}), None));
        }
        for e in &built.excluded {
            let id = e["id"].as_str().unwrap_or_default();
            let runner = serde_json::from_str::<Value>(id)
                .ok()
                .and_then(|v| v[0].as_str().map(str::to_owned));
            let why = exclusion_reason(id, e["reason"].as_str().unwrap_or_default(), None);
            ro.exclusions.push((runner.unwrap_or_default(), why));
        }
    }
    let decided = decide(ctx, &config, request, ro.is_some()).await?;
    let mut result = decided.preview;
    if let Some(ro) = ro {
        ro.engine_not_running = decided.not_running;
    }
    let mut uncertainty: Vec<Value> = built
        .candidates
        .iter()
        .filter(|c| c.get("capacityKnown") != Some(&json!(true)))
        .map(|c| {
            json!(format!(
                "{}: capacity unknown",
                c.get("id").and_then(Value::as_str).unwrap_or_default()
            ))
        })
        .collect();
    uncertainty.extend(
        inventory
            .iter()
            .filter(|m| {
                m.get("binding")
                    .is_some_and(|b| b["kind"] == "executor-default")
            })
            .map(|m| {
                json!(format!(
                    "{}: executor default model unresolved",
                    m.get("runner").and_then(Value::as_str).unwrap_or_default()
                ))
            }),
    );
    uncertainty.push(json!(
        "Preview uses cached observations and makes no reservation; dispatch may differ."
    ));
    excluded.extend(built.excluded);
    result["excluded"] = json!(excluded);
    result["uncertainty"] = json!(uncertainty);
    Ok((result, status))
}

/// The strategy a request reads, with the loader's own error for one that does not load and
/// the draft refusals of `strategy.preview`.
fn strategy_or_error(ctx: &Ctx, input: &Object) -> Result<Value, CoreError> {
    match strategy_of(ctx, input) {
        Some(strategy) => strategy,
        None if input.contains_key("strategyDraft") => {
            Err(CoreError::new(Code::InvalidInput, "Invalid strategy draft")
                .hint("The base strategy could not be read."))
        }
        None => Err(load_strategy(&ctx.pacer_home).err().map_or_else(
            || internal("the strategy changed while it was being read"),
            CoreError::from,
        )),
    }
}

/// `dispatch.preview` and `dispatch.explain`: native for every input, so a core-off service never
/// forwards them. A request the schema refuses answers its issues; an explain without a `kind`
/// detects it with the rules classifier; a strategy whose engine is a plugin asks it (a preview
/// starts it, an explanation only asks one that is running and otherwise ranks by the ladder).
pub async fn dispatch_preview(
    ctx: &Ctx,
    op: &str,
    params: Value,
    bridge: &mut dyn Bridge,
) -> Result<Value, CoreError> {
    authorize(ctx)?;
    let ctx = &Ctx {
        now: now(ctx),
        ..ctx.clone()
    };
    let explain = op == "dispatch.explain";
    let input = validate(explain, &params)
        .map_err(|issues| CoreError::new(Code::InvalidInput, issues.join("; ")))?;
    if explain {
        let providers = || {
            load_strategy(&ctx.pacer_home)
                .ok()
                .and_then(|s| {
                    s["providers"]
                        .as_object()
                        .map(|p| p.keys().cloned().collect())
                })
                .unwrap_or_default()
        };
        if ctx.env.contains_key("PACER_WORK_GRANT")
            || std::env::current_dir().map_or(true, |cwd| executor_session(ctx, &cwd, providers))
        {
            return Err(CoreError::new(
                Code::NotAllowed,
                "Route explanations are not available to executor sessions",
            ));
        }
    }
    let kind = text(&input, "kind");
    if explain && let Some(kind) = kind.filter(|k| !TASK_KINDS.contains(k)) {
        return Err(
            CoreError::new(Code::InvalidInput, format!("Unknown kind \"{kind}\""))
                .hint(format!("Allowed kinds: {}", TASK_KINDS.join(", "))),
        );
    }
    let strategy = strategy_or_error(ctx, &input)?;
    let r = Request {
        input: &input,
        strategy: &strategy,
        draft: input.get("strategyDraft"),
        now: ctx.now,
        bound: None,
    };
    if !explain {
        let difficulty = "standard";
        let (result, _) = preview(ctx, &r, bridge, None, difficulty, false).await?;
        return Ok(result);
    }
    let requested = match text(&input, "executor") {
        None => None,
        Some(executor) => Some(
            resolve_runner(&strategy, executor)
                .and_then(|runner| runner["id"].as_str())
                .ok_or_else(|| {
                    let runners = strategy["runners"].as_object().into_iter();
                    let configured: Vec<&str> =
                        runners.flat_map(|r| r.keys()).map(String::as_str).collect();
                    CoreError::new(
                        Code::UnknownExecutor,
                        format!("Unknown executor \"{executor}\""),
                    )
                    .hint(format!("Configured: {}", configured.join(", ")))
                })?
                .to_owned(),
        ),
    };
    // With no kind, the plugin that provides the `rules` classifier answers over the goal alone
    // (TypeScript `detectKind`): nothing is logged and no other adapter is consulted. A
    // `classifier` section that fails validation (`classifierConfig`), or no plugin to answer
    // (`pacer-classify` off), leaves the kind unknown and adds `classifier_unavailable` to the
    // uncertainty with the reason.
    let mut issue: Option<Value> = None;
    let kind: Value = match kind {
        Some(kind) => json!({"value": kind, "source": "given"}),
        None if !classifier_valid(&strategy) => {
            issue = Some(info(
                "classifier_unavailable",
                json!({"error": "invalid_config"}),
                None,
            ));
            json!({"value": null, "source": "unknown"})
        }
        None => {
            let detected = match detect_kind(ctx, &strategy, &input).await {
                Ok(value) => value.filter(|value| TASK_KINDS.contains(&value.as_str())),
                Err(code) => {
                    issue = Some(info(
                        "classifier_unavailable",
                        json!({ "error": code }),
                        None,
                    ));
                    None
                }
            };
            match detected {
                Some(value) => json!({"value": value, "source": "detected"}),
                None => json!({"value": null, "source": "unknown"}),
            }
        }
    };
    let with_issue = |mut explanation: Value| {
        if let (Some(issue), Some(list)) = (&issue, explanation["uncertainty"].as_array_mut()) {
            list.push(issue.clone());
        }
        explanation
    };
    let store = ReadOnlyStore::open(&ctx.pacer_home, false)?;
    let pause = read_pause(ctx);
    let mut ro = ReadOnly {
        store,
        exclusions: Vec::new(),
        uncertainty: Vec::new(),
        admission_hooks: false,
        engine_not_running: None,
    };
    if text(&input, "via") == Some("delegate") {
        let ranked = explain_delegate(
            ctx,
            &r,
            bridge,
            &mut ro,
            &kind,
            requested.as_deref(),
            pause.as_ref(),
        )
        .await?;
        return Ok(with_issue(ranked));
    }
    let difficulty = text(&input, "difficulty").unwrap_or("standard");
    let planner = input.get("allowDelegation") == Some(&json!(true));
    // The ladder preview asks for the detected kind, as `previewDispatch` is given it.
    let mut with_kind = input.clone();
    if let Some(detected) = kind["value"].as_str() {
        with_kind.insert("kind".to_owned(), json!(detected));
    }
    let r = Request {
        input: &with_kind,
        ..r
    };
    let (preview, status) = preview(ctx, &r, bridge, Some(&mut ro), difficulty, planner).await?;
    let explain = Explain {
        strategy: &strategy,
        kind: &kind,
        requested: requested.as_deref(),
        status: &status,
        store: &ro.store,
        pause: pause.as_ref(),
        admission_hooks: ro.admission_hooks,
        draft: r.draft.is_some(),
        now: ctx.now,
    };
    let ladder = LadderPreview {
        preview: &preview,
        exclusions: &ro.exclusions,
        uncertainty: &ro.uncertainty,
        engine_not_running: ro.engine_not_running.as_deref(),
    };
    build_explanation(&explain, &ladder).map(with_issue)
}

/// The kind the `rules` adapter detects in the goal, or the code of the error that kept it from
/// answering (`failed` for one without a code). A plugin may answer, so it runs off the async threads.
async fn detect_kind(
    ctx: &Ctx,
    strategy: &Value,
    input: &Object,
) -> Result<Option<String>, String> {
    let (ctx, strategy) = (ctx.clone(), strategy.clone());
    let state = json!({"goal": text(input, "goal").unwrap_or_default()});
    let answer = tokio::task::spawn_blocking(move || {
        let timeout = Config::from_strategy(&strategy).timeout;
        default_adapters(&ctx, &strategy)
            .get("rules")
            .ok_or_else(|| "failed".to_owned())?
            .ask(&state, Decision::TaskKind, timeout)
    })
    .await
    .map_err(|_| "failed".to_owned())?;
    match answer {
        Ok(answer) => Ok(answer.value.as_str().map(str::to_owned)),
        // An adapter's error is text; only "nothing provides it" carries its code there.
        Err(error) if error.starts_with("plugin_unavailable: ") => Err("plugin_unavailable".into()),
        Err(_) => Err("failed".into()),
    }
}

/// `classifierConfig(strategy)` accepts the strategy's `classifier` section: provider tiers are
/// keyed by resolved runner id, as TypeScript maps them before validating.
fn classifier_valid(strategy: &Value) -> bool {
    let mut section = strategy.get("classifier").cloned();
    if let Some(Value::Object(map)) = section.as_mut()
        && let Some(Value::Object(tiers)) = map.get("tiers")
    {
        let resolved: Map<String, Value> = tiers
            .iter()
            .map(|(id, tier)| {
                let key = resolve_runner(strategy, id)
                    .and_then(|runner| runner["id"].as_str())
                    .unwrap_or(id);
                (key.to_owned(), tier.clone())
            })
            .collect();
        map.insert("tiers".to_owned(), Value::Object(resolved));
    }
    let providers = strategy["providers"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    classifier_problems(section.as_ref(), &providers).is_empty()
}

/// `explainRankedDispatch` for a delegated (not conversation) request.
async fn explain_delegate(
    ctx: &Ctx,
    r: &Request<'_>,
    bridge: &mut dyn Bridge,
    ro: &mut ReadOnly,
    kind: &Value,
    requested: Option<&str>,
    pause: Option<&Value>,
) -> Result<Value, CoreError> {
    let strategy = r.strategy;
    let projects = read_project_strategies(&ctx.pacer_home).map_err(policy_error)?;
    let repo = policy_repo_read_only(ctx, text(r.input, "repo").unwrap_or_default(), &projects)?;
    let selection = project_selection(
        strategy,
        repo["key"].as_str().unwrap_or_default(),
        &projects,
    );
    let conversation = text(r.input, "interactionMode") == Some("conversation");
    let status = r.status(ctx, bridge, conversation).await?;
    let difficulty = text(r.input, "difficulty").unwrap_or("standard");
    let config = match &strategy["dispatch"] {
        Value::Null => default_dispatch_config(),
        config => config.clone(),
    };
    let tier = fallback_tier(difficulty, &config["tierTargets"], None);
    let ranking = if conversation {
        r.rank_conversation(&status, selection.as_ref(), tier, requested)
    } else {
        r.rank(&status, selection.as_ref(), false, tier)
    };
    let use_ = slot_use_with_sessions(ctx, &ro.store.slot_tasks()?);
    let ranked: Vec<Value> = ranking["ranked"].as_array().cloned().unwrap_or_default();
    let (guards, hooks) = r.guards(&ids(&ranking["ranked"]), bridge).await?;
    let mut blocked: Vec<(String, String)> = Vec::new();
    let mut eligible: Vec<Value> = Vec::new();
    for (candidate, guard) in ranked.into_iter().zip(guards) {
        let id = candidate["id"].as_str().unwrap_or_default().to_owned();
        match guard.or_else(|| slot_block(strategy, &id, &use_)) {
            Some(guard) => blocked.push((id, guard)),
            None => eligible.push(candidate),
        }
    }
    let limit = |id: &str| slot_limit(strategy, id).executor;
    let eligible = balance_by_load(&eligible, strategy, &use_, &by_id(&status).into(), limit);
    let input = Value::Object(r.input.clone());
    let explain = Explain {
        strategy,
        kind,
        requested,
        status: &status,
        store: &ro.store,
        pause,
        admission_hooks: hooks,
        draft: r.draft.is_some(),
        now: ctx.now,
    };
    let ranked = Ranked {
        input: &input,
        ranking: &ranking,
        guards: &blocked,
        eligible: &eligible,
        selection: selection.as_ref(),
    };
    Ok(explain_ranked(&explain, &ranked))
}

/// What one managed task asks of its own resolve.
pub struct TaskDispatch<'a> {
    /// The task record and its work node.
    pub task: &'a Value,
    pub work: &'a Value,
    pub strategy: &'a Value,
    /// The status the caller holds, not a cache-only read.
    pub status: Value,
    /// Candidate ids this task already ran, and runners route admission removed.
    pub tried: &'a [String],
    pub excluded_runners: &'a [String],
    /// Judge each runner by native-control enforcement, as strict work is (`getWork(...).options.delegationEnforcement`).
    pub strict: bool,
}

/// `resolveTaskDispatch`: `previewDispatch` bound to a managed task (its enforcement mode, its
/// own slot excluded from the load, the tried candidates and removed runners left out). A
/// plugin engine is asked as in a preview, with the ladder when `engineFallback` says so.
pub async fn task_dispatch(
    ctx: &Ctx,
    input: TaskDispatch<'_>,
    bridge: &mut dyn Bridge,
) -> Result<Value, CoreError> {
    let (task, options) = (input.task, &input.work["options"]);
    let mut params = json!({"repo": task["brief"]["repo"], "goal": task["brief"]["goal"]});
    if let Some(kind) = options["kind"].as_str().or_else(|| task["kind"].as_str()) {
        params["kind"] = json!(kind);
    }
    for key in ["requirements", "preferences", "model"] {
        if !options[key].is_null() {
            params[key] = options[key].clone();
        }
    }
    let parsed = validate(false, &params).map_err(|issues| {
        CoreError::new(Code::InvalidInput, "Invalid dispatch preview input").hint(issues.join("; "))
    })?;
    let mut status = input.status;
    if let Some(providers) = status["providers"].as_array_mut() {
        mark_unsupported(input.strategy, providers, &LocalHost);
    }
    let bound = Bound {
        task_id: task["id"].as_str().unwrap_or_default(),
        status,
        strict: input.strict,
        tried: input.tried,
        excluded_runners: input.excluded_runners,
    };
    let r = Request {
        input: &parsed,
        strategy: input.strategy,
        draft: None,
        now: ctx.now,
        bound: Some(&bound),
    };
    let difficulty = options["difficulty"].as_str().unwrap_or("standard");
    let planner = options["allowDelegation"] == true;
    preview(ctx, &r, bridge, None, difficulty, planner)
        .await
        .map(|(result, _)| result)
}

/// The bridge of a caller that holds its own status: the guards and enforcement reads are
/// answered here, the usage broker is never asked.
pub struct LocalBridge {
    pub ctx: Ctx,
}

impl Bridge for LocalBridge {
    fn status(&mut self, _: Value) -> OpFuture<'_> {
        Box::pin(async {
            Err(CoreError::new(
                Code::Unavailable,
                "a task-bound dispatch holds its own status",
            ))
        })
    }
    fn parts(&mut self, params: Value) -> OpFuture<'_> {
        let ctx = self.ctx.clone();
        Box::pin(async move { crate::guards::native_parts(&ctx, &params) })
    }
}

#[cfg(test)]
mod tests;

/// `prepareLaunch`: the status after the usage of `runner`'s account is read again, and the
/// runner's eligibility state in it (`eligible`, `uncertain`, `ineligible`). When the compute
/// fails the last status stands with its providers uncertain (`refresh_failed`), except the
/// ineligible ones whose evidence is still valid. `None` with no status or no such runner.
pub async fn prepare_launch(
    cache: &pacer_status::cache::StatusCache,
    ctx: &Ctx,
    runner: &str,
) -> Option<Value> {
    let strategy = load_strategy(&ctx.pacer_home).ok()?;
    let account = strategy["runners"][runner]["account"].as_str()?.to_owned();
    let row = strategy["accounts"][&account].clone();
    // An account whose usage cannot be read again is not refreshed (`usageRefreshCapability`).
    let refresh = if pacer_config::usage_refresh::refresh_capability(&row) == "unavailable" {
        Vec::new()
    } else {
        vec![account]
    };
    let mut status = match cache.compute_refreshing(ctx, &refresh).await {
        Ok(status) => status,
        Err(_) => {
            let mut previous = cache.get().await.ok()?;
            for provider in previous["providers"].as_array_mut()? {
                let held = provider["eligibility"].clone();
                let valid = held["validUntil"].is_null()
                    || held["validUntil"].as_f64().is_some_and(|v| v > ctx.now);
                if !(held["state"] == "ineligible" && valid) {
                    provider["eligibility"] = json!({"state": "uncertain",
                        "reasons": [{"code": "refresh_failed", "evidenceIds": []}],
                        "evaluatedAt": ctx.now, "validUntil": null,
                        "evidenceAgeS": held["evidenceAgeS"].clone(),
                        "availability": "unknown", "budget": "unknown", "spendingRisk": "unknown"});
                }
            }
            previous
        }
    };
    let eligible: Vec<Value> = status["providers"]
        .as_array()?
        .iter()
        .filter(|p| p["eligibility"]["state"] == "eligible")
        .map(|p| p["id"].clone())
        .collect();
    let provider = status["providers"]
        .as_array_mut()?
        .iter()
        .find(|p| p["id"] == runner)?;
    let state = provider["eligibility"]["state"].as_str();
    let hosts = strategy.get("hosts").cloned().unwrap_or(Value::Null);
    Some(json!({
        "state": state.unwrap_or("uncertain"),
        "eligible": eligible,
        "revision": provider["evidenceRevision"].clone(),
        "validUntil": provider["eligibility"]["validUntil"].clone(),
        "scope": pacer_status::evidence::account_scope(&row, &hosts),
    }))
}

/// `launchEvidenceCurrent`: no provider I/O while a launch reservation is held. The evidence
/// the pick was judged on has not expired or changed, and the runner is not blocked or broken.
pub fn launch_evidence_current(ctx: &Ctx, prepared: &Value, runner: &str) -> bool {
    let live = prepared["validUntil"].is_null()
        || prepared["validUntil"].as_f64().is_some_and(|v| v > ctx.now);
    let same = prepared["revision"].is_null()
        || pacer_status::evidence::read_evidence(ctx, &prepared["scope"])["revision"]
            == prepared["revision"];
    live && same
        && !pacer_status::marks::read_blocked(ctx).contains_key(runner)
        && !pacer_status::marks::read_broken(ctx).contains_key(runner)
}
