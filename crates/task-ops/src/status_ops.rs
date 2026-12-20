//! P5c/P5d status ops that compose from usage-broker injections. Project policy reads
//! `project-strategies.json` and the repository registry; ranking, the rules classifier
//! (`goal`), the planner tier fallback (`difficulty`) and the host and driver exclusions run in
//! `pacer-routing`.
#![allow(clippy::result_large_err)]
use pacer_config::strategy::load_strategy;
use pacer_dispatch_ops::policy::{policy_error, policy_repo, require_policy_identity};
use pacer_engine::usage_broker;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_lifecycle::read_project_strategies;
use pacer_read_model::retry;
use pacer_routing::{
    capacity::SlotUse,
    classifier::default_adapters,
    classify::{Ask, Config as ClassifierConfig, Decision, KINDS, decide},
    project::project_selection,
    route::{RouteRequest, route},
    support::{LocalHost, mark_unsupported},
};
use pacer_store::{TaskFilter, TaskStore};
use serde_json::{Map, Value, json};

const TASK_KINDS: &[&str] = &[
    "boilerplate",
    "tests",
    "docs",
    "rename",
    "migration",
    "feature",
    "debug",
    "refactor",
    "performance",
    "unfamiliar-code",
    "research",
];

const SLOT_STATES: &[&str] = &["running", "needs_input"];

pub fn needs_usage_broker(op: &str) -> bool {
    matches!(
        op,
        "limits.check"
            | "routing.status"
            | "routing.route"
            | "task.retry_options"
            | "task.get"
            | "strategy.preview"
            | "runner.list"
            | "mode.hold"
    )
}

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn object(params: &Value) -> Result<&serde_json::Map<String, Value>, CoreError> {
    params.as_object().ok_or_else(|| {
        invalid(format!(
            "params: Invalid input: expected object, received {}",
            type_name(params)
        ))
    })
}

fn broker_unavailable(message: &str) -> OpFuture<'_> {
    Box::pin(async move { Err(CoreError::new(Code::Unavailable, message)) })
}

pub fn limits_check_stub(_: &Ctx, _: Value) -> OpFuture<'_> {
    broker_unavailable("limits.check requires the usage broker bridge")
}

pub fn routing_status_stub(_: &Ctx, _: Value) -> OpFuture<'_> {
    broker_unavailable("routing.status requires the usage broker bridge")
}

pub fn routing_route_stub(_: &Ctx, _: Value) -> OpFuture<'_> {
    broker_unavailable("routing.route requires the usage broker bridge")
}

pub async fn limits_check(ctx: &Ctx, params: Value, parts: Value) -> Result<Value, CoreError> {
    let map = object(&params)?;
    if !map.is_empty() {
        return Err(invalid("params: Unrecognized key(s) in object"));
    }
    let strategy = parts_strategy(ctx, &parts)?;
    Ok(usage_broker::limits_check(ctx, &strategy, &parts))
}

/// FIX3: the optional `repo` of `routing.status` and `snapshot.get`, as the one key they take.
pub fn repo_param(params: &Value) -> Result<Option<String>, CoreError> {
    let map = object(params)?;
    if let Some(key) = map.keys().find(|key| key.as_str() != "repo") {
        return Err(invalid(format!(
            "params: Unrecognized key(s) in object: '{key}'"
        )));
    }
    match map.get("repo") {
        None => Ok(None),
        Some(Value::String(repo)) if !repo.is_empty() && repo.chars().count() <= 4096 => {
            Ok(Some(repo.clone()))
        }
        Some(Value::String(_)) => Err(invalid(
            "repo: Invalid input: expected 1 to 4096 characters",
        )),
        Some(other) => Err(invalid(format!(
            "repo: Invalid input: expected string, received {}",
            type_name(other)
        ))),
    }
}

/// FIX3: a status read for `repo` lists the runners its project policy leaves out as excluded.
/// Reads the registry and the policy file only; a repository with no executor policy changes
/// nothing, and a repo that cannot be named is refused as `routing.route` refuses it.
pub fn scope_status_to_repo(
    ctx: &Ctx,
    strategy: &Value,
    status: &mut Value,
    repo: &str,
) -> Result<(), CoreError> {
    let projects = read_project_strategies(&ctx.pacer_home).map_err(policy_error)?;
    let repo = pacer_dispatch_ops::policy::policy_repo_read_only(ctx, repo, &projects)?;
    let key = repo["key"].as_str().unwrap_or_default();
    if let Some(selection) = project_selection(strategy, key, &projects) {
        pacer_routing::route::scope_status(strategy, status, &selection);
    }
    Ok(())
}

pub async fn routing_status(ctx: &Ctx, params: Value, parts: Value) -> Result<Value, CoreError> {
    let repo = repo_param(&params)?;
    let strategy = parts_strategy(ctx, &parts)?;
    let mut parts = parts;
    if let Some(providers) = parts["providers"].as_array_mut() {
        mark_unsupported(&strategy, providers, &LocalHost);
    }
    let mut status = usage_broker::routing_status(ctx, &strategy, &parts);
    if let Some(repo) = repo {
        scope_status_to_repo(ctx, &strategy, &mut status, &repo)?;
    }
    Ok(status)
}

/// The strategy the TypeScript parts were computed against: the bridge carries
/// the snapshot `{path, name, text}` (as the account-list bridge does), and
/// parsing that text keeps rows and runners in one strategy even if the file
/// changes between the TS read and this op. A core without the snapshot field
/// keeps the host's own read.
fn parts_strategy(ctx: &Ctx, parts: &Value) -> Result<Value, CoreError> {
    let snapshot = &parts["strategy"];
    match (
        snapshot["path"].as_str(),
        snapshot["name"].as_str(),
        snapshot["text"].as_str(),
    ) {
        (Some(path), Some(name), Some(text)) => {
            pacer_config::strategy::parse_strategy(text, std::path::Path::new(path), name)
                .map_err(|error| invalid(error.to_string()))
        }
        _ => load_strategy(&ctx.pacer_home).map_err(|error| invalid(error.to_string())),
    }
}

/// The parsed `routing.route` params.
struct RouteParams {
    kind: Option<String>,
    goal: Option<String>,
    repo: Option<String>,
    difficulty: Option<String>,
}

/// `{kind: z.enum(KINDS).optional(), goal, repo: z.string().min(1).optional(), difficulty:
/// z.enum(["simple","standard","complex"]).optional()}`: unknown keys are stripped, and every
/// issue is reported in schema order.
fn parse_route_params(params: &Value) -> Result<RouteParams, CoreError> {
    let empty = Map::new();
    let map = match params {
        Value::Null => &empty,
        other => object(other)?,
    };
    let mut issues = Vec::new();
    let mut choice = |key: &str, options: &[&str]| match map.get(key) {
        None => None,
        Some(Value::String(value)) if options.contains(&value.as_str()) => Some(value.clone()),
        Some(_) => {
            let list: Vec<_> = options.iter().map(|k| format!("\"{k}\"")).collect();
            issues.push(format!(
                "{key}: Invalid option: expected one of {}",
                list.join("|")
            ));
            None
        }
    };
    let kind = choice("kind", TASK_KINDS);
    let mut text = |key: &str| match map.get(key) {
        None => None,
        Some(Value::String(value)) if value.is_empty() => {
            issues.push(format!(
                "{key}: Too small: expected string to have >=1 characters"
            ));
            None
        }
        Some(Value::String(value)) => Some(value.clone()),
        Some(other) => {
            issues.push(format!(
                "{key}: Invalid input: expected string, received {}",
                type_name(other)
            ));
            None
        }
    };
    let goal = text("goal");
    let repo = text("repo");
    let difficulty = {
        let mut choice = |key: &str, options: &[&str]| match map.get(key) {
            None => None,
            Some(Value::String(value)) if options.contains(&value.as_str()) => Some(value.clone()),
            Some(_) => {
                let list: Vec<_> = options.iter().map(|k| format!("\"{k}\"")).collect();
                issues.push(format!(
                    "{key}: Invalid option: expected one of {}",
                    list.join("|")
                ));
                None
            }
        };
        choice("difficulty", &["simple", "standard", "complex"])
    };
    if !issues.is_empty() {
        return Err(invalid(issues.join("; ")));
    }
    Ok(RouteParams {
        kind,
        goal,
        repo,
        difficulty,
    })
}

/// A classification failure keeps its code: `plugin_unavailable: <why>` is the registry's refusal.
fn classifier_error(error: String) -> CoreError {
    match error.strip_prefix("plugin_unavailable: ") {
        Some(why) => CoreError::new(Code::PluginUnavailable, why),
        None => internal(error),
    }
}

fn internal(error: impl ToString) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}

/// `routing.route`: project policy for `repo` (FIX3 lists what it leaves out), the rules
/// classifier for a `goal` (FIX5), the planner tier fallback for `difficulty`, host and driver
/// exclusions, and `balanceByLoad` over the slot-holding tasks when `pacing.balance` is
/// least-loaded. Policy refusals precede the status read, as in TypeScript, and rows and
/// runners stay in one strategy: the snapshot the parts were computed against wins over a
/// reload (see `parts_strategy`).
pub async fn routing_route(
    ctx: &Ctx,
    params: Value,
    parts: OpFuture<'_>,
) -> Result<Value, CoreError> {
    let RouteParams {
        mut kind,
        goal,
        repo,
        difficulty,
    } = parse_route_params(&params)?;
    // `route`'s default `s = loadStrategy(ctx)` runs before the repo is resolved: a strategy that
    // does not load answers first, with `loadStrategy`'s text.
    load_strategy(&ctx.pacer_home)?;
    // Policy refusals still precede the status read, as in TypeScript.
    let policy = match &repo {
        None => None,
        Some(value) => {
            let projects = read_project_strategies(&ctx.pacer_home).map_err(policy_error)?;
            let repo = policy_repo(ctx, value, &projects).map_err(|mut error| {
                // A relative value names a registered repository: say which one is unknown.
                if !std::path::Path::new(value).is_absolute()
                    && error.message == "repo must be an absolute path or a registered repo key"
                {
                    error = error.hint(format!("No repository is registered as {value}."));
                }
                error
            })?;
            Some((
                repo["key"].as_str().unwrap_or_default().to_owned(),
                projects,
            ))
        }
    };
    let parts = parts.await?;
    let strategy = parts_strategy(ctx, &parts)?;
    if let (None, Some(goal)) = (&kind, &goal) {
        let state = json!({"goal": goal, "planner_kind": null});
        // The configured adapter may make a blocking HTTP call (S2.3), so it runs off the
        // async workers. A failure of any kind falls back to the rules inside `decide`.
        let (task_ctx, task_strategy) = (ctx.clone(), strategy.clone());
        // TS `route` calls `decide` with no catch, so a failure (a disabled `pacer-classify`
        // is `plugin_unavailable`) is the answer; only the drain's callers swallow it.
        let decided = tokio::task::spawn_blocking(move || {
            decide(
                &task_ctx,
                &ClassifierConfig::from_strategy(&task_strategy),
                &default_adapters(&task_ctx, &task_strategy),
                &Ask {
                    decision: Decision::TaskKind,
                    state: &state,
                    acted_on: false,
                    task_id: None,
                    use_adapter: None,
                },
            )
            .map(|d| d.answer.value)
        })
        .await
        .map_err(internal)?
        .map_err(classifier_error)?;
        kind = decided
            .as_str()
            .filter(|v| KINDS.contains(v))
            .map(str::to_owned);
    }
    let selection = policy
        .as_ref()
        .and_then(|(key, projects)| project_selection(&strategy, key, projects));
    let slots = if strategy["pacing"]["balance"] == "least-loaded" {
        let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
        let filter = TaskFilter {
            states: Some(SLOT_STATES),
            ..TaskFilter::default()
        };
        SlotUse::from_tasks(&store.list(&filter).map_err(internal)?)
    } else {
        SlotUse::default()
    };
    let providers = parts["providers"].as_array().cloned().unwrap_or_default();
    Ok(route(&RouteRequest {
        strategy: &strategy,
        providers: &providers,
        kind: kind.as_deref(),
        selection: selection.as_ref(),
        difficulty: difficulty.as_deref(),
        slots: &slots,
        hosts: &LocalHost,
    }))
}

pub fn task_retry_options_stub(_: &Ctx, _: Value) -> OpFuture<'_> {
    broker_unavailable("task.retry_options requires the usage broker bridge")
}

fn parse_retry_id(params: &Value) -> Result<&str, CoreError> {
    let id = match params {
        Value::Null => None,
        Value::Object(map) => map.get("id"),
        other => {
            return Err(invalid(format!(
                "params: Invalid input: expected object, received {}",
                type_name(other)
            )));
        }
    };
    let id = match id {
        None => {
            return Err(invalid(
                "id: Invalid input: expected string, received undefined",
            ));
        }
        Some(Value::String(id)) => id,
        Some(other) => {
            return Err(invalid(format!(
                "id: Invalid input: expected string, received {}",
                type_name(other)
            )));
        }
    };
    if id.is_empty() {
        return Err(invalid(
            "id: Too small: expected string to have >=1 characters",
        ));
    }
    if id.encode_utf16().count() > 128 {
        return Err(invalid(
            "id: Too big: expected string to have <=128 characters",
        ));
    }
    Ok(id)
}

fn read_model_error(error: pacer_read_model::Error) -> CoreError {
    match error {
        pacer_read_model::Error::Store(pacer_store::StoreError::UnknownTask(id)) => {
            CoreError::new(Code::UnknownTask, format!("unknown task {id}"))
        }
        other => CoreError::new(Code::Internal, other.to_string()),
    }
}

/// Broker readings are requested only after the task resolves, as TS reads
/// status only after `get`.
pub async fn task_retry_options(
    ctx: &Ctx,
    params: Value,
    parts: OpFuture<'_>,
) -> Result<Value, CoreError> {
    let id = parse_retry_id(&params)?;
    let mut store = pacer_store::TaskStore::open(&ctx.pacer_home)
        .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
    let task = retry::retry_task(&mut store, id).map_err(read_model_error)?;
    let Some(selection) = retry_inputs(ctx, &task)? else {
        return Ok(json!([]));
    };
    let parts = parts.await?;
    retry_options_with(ctx, &mut store, &task, parts, selection.as_ref())
}

/// The project selection `optionsFor` reads before any usage reading. `None`: a strategy that
/// does not load offers no options (it is not an error). A policy refusal is the error.
pub(crate) fn retry_inputs(ctx: &Ctx, task: &Value) -> Result<Option<Option<Value>>, CoreError> {
    if load_strategy(&ctx.pacer_home).is_err() {
        return Ok(None);
    }
    retry_selection(ctx, task).map(Some)
}

/// The options for `task` from the broker `parts`, shared by `task.retry_options` and `task.get`.
pub(crate) fn retry_options_with(
    ctx: &Ctx,
    store: &mut pacer_store::TaskStore,
    task: &Value,
    mut parts: Value,
    selection: Option<&Value>,
) -> Result<Value, CoreError> {
    apply_build_exclusions(ctx, &mut parts)?;
    retry::retry_options(ctx, store, task, &parts, selection).map_err(read_model_error)
}

/// Marks the provider rows this build cannot run. Fails closed: when the snapshot strategy does
/// not parse (a `config.set` race), the strategy on disk decides; with neither, the options are
/// refused rather than offered unfiltered.
fn apply_build_exclusions(ctx: &Ctx, parts: &mut Value) -> Result<(), CoreError> {
    let strategy = parts_strategy(ctx, parts).or_else(|_| {
        load_strategy(&ctx.pacer_home)
            .map_err(|error| invalid(format!("retry options need a readable strategy: {error}")))
    })?;
    if let Some(providers) = parts["providers"].as_array_mut() {
        mark_unsupported(&strategy, providers, &LocalHost);
    }
    Ok(())
}

/// `optionsFor`'s project selection: the stored repository, else the registered checkout of
/// `brief.repo`, else its unverified identity, which a strict policy refuses.
fn retry_selection(ctx: &Ctx, task: &Value) -> Result<Option<Value>, CoreError> {
    let home = &ctx.pacer_home;
    let Ok(strategy) = load_strategy(home) else {
        return Ok(None);
    };
    let projects = read_project_strategies(home).map_err(policy_error)?;
    let brief_repo = task["brief"]["repo"].as_str().unwrap_or_default();
    let repo = match task.get("repo").filter(|repo| !repo.is_null()) {
        Some(repo) => repo.clone(),
        None => pacer_repos::registered_repo(home, brief_repo).unwrap_or_else(|| {
            let mut repo = pacer_repos::repo_for(home, brief_repo);
            repo["identityUnverified"] = json!(true);
            repo
        }),
    };
    require_policy_identity(&repo, &projects)?;
    let key = repo["key"].as_str().unwrap_or_default();
    Ok(project_selection(&strategy, key, &projects).map(|s| s.to_json()))
}

/// Native registry entries for status operations using injected broker data.
pub const fn ops() -> &'static [pacer_foundation::api::NativeOp] {
    use pacer_foundation::api::NativeOp;
    &[
        NativeOp {
            name: "limits.check",
            call: limits_check_stub,
        },
        NativeOp {
            name: "routing.status",
            call: routing_status_stub,
        },
        NativeOp {
            name: "routing.route",
            call: routing_route_stub,
        },
        NativeOp {
            name: "task.retry_options",
            call: task_retry_options_stub,
        },
    ]
}

#[cfg(test)]
#[path = "status_ops/tests.rs"]
mod tests;
