//! P5c/P5d status ops that compose from usage-broker injections. Project policy reads
//! `project-strategies.json` and the repository registry; ranking, the rules classifier
//! (`goal`), the planner tier fallback (`difficulty`) and the host and driver exclusions run in
//! `pacer-routing`. Inputs only TypeScript reads stay forwarded.
#![allow(clippy::result_large_err)]
use pacer_config::strategy::load_strategy;
use pacer_config_ops::strategy_load::native_load;
use pacer_dispatch_ops::policy::{
    agent_sessions_may_hold_slots, policy_error, policy_needs_core, policy_repo, repo_needs_core,
    require_policy_identity,
};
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
    classify::{Config as ClassifierConfig, classify_task_kind},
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
            | "strategy.preview"
            | "runner.list"
            | "mode.hold"
    )
}

/// The active strategy when Rust and Bun load the same file alike. Rust resolves an absolute
/// or dotted active name to another file than Node's `path.join`, so `load_strategy` alone
/// may read a strategy without TypeScript's host runners.
fn native_strategy(ctx: &Ctx) -> Option<Value> {
    native_load(&ctx.pacer_home).and_then(Result::ok)
}

/// `task.retry_options` forwards for a strategy Rust does not load as Bun does and a project
/// policy only TypeScript reads.
pub fn task_retry_options_stays_forwarded(ctx: &Ctx) -> bool {
    native_strategy(ctx).is_none() || policy_needs_core(ctx)
}

/// `routing.route` forwards for a strategy Rust does not load as Bun does, a relative `repo`
/// that names no registered repository (Core's working directory), a policy or registry only
/// TypeScript reads, and a least-loaded balance that live agent sessions may affect.
pub fn routing_route_stays_forwarded(ctx: &Ctx, params: &Value) -> bool {
    let repo = params
        .get("repo")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let Some(strategy) = native_strategy(ctx) else {
        return true;
    };
    if repo.is_some_and(|repo| repo_needs_core(ctx, repo, true)) {
        return true;
    }
    strategy["pacing"]["balance"] == "least-loaded" && agent_sessions_may_hold_slots(ctx)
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

pub async fn routing_status(ctx: &Ctx, params: Value, parts: Value) -> Result<Value, CoreError> {
    let map = object(&params)?;
    if !map.is_empty() {
        return Err(invalid("params: Unrecognized key(s) in object"));
    }
    let strategy = parts_strategy(ctx, &parts)?;
    let mut parts = parts;
    if let Some(providers) = parts["providers"].as_array_mut() {
        mark_unsupported(&strategy, providers, &LocalHost);
    }
    Ok(usage_broker::routing_status(ctx, &strategy, &parts))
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
    // Policy refusals still precede the status read, as in TypeScript.
    let policy = match &repo {
        None => None,
        Some(value) => {
            let projects = read_project_strategies(&ctx.pacer_home).map_err(policy_error)?;
            let repo = policy_repo(ctx, value, &projects)?;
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
        kind = tokio::task::spawn_blocking(move || {
            classify_task_kind(
                &task_ctx,
                &ClassifierConfig::from_strategy(&task_strategy),
                &default_adapters(&task_ctx, &task_strategy),
                &state,
                None,
                false,
            )
        })
        .await
        .map_err(internal)?
        .map(|(kind, _)| kind);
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
    let selection = retry_selection(ctx, &task)?;
    let mut parts = parts.await?;
    apply_build_exclusions(ctx, &mut parts)?;
    retry::retry_options(ctx, &mut store, &task, &parts, selection.as_ref())
        .map_err(read_model_error)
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
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use pacer_foundation::Ctx;
    use serde_json::json;
    use std::collections::HashMap;
    use tempfile::tempdir;

    #[tokio::test]
    async fn rejects_unknown_params() {
        let dir = tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let pacer_home = home.join(".pacer");
        std::fs::create_dir_all(&pacer_home).unwrap();
        std::fs::write(
            pacer_home.join("strategy.yaml"),
            "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\n",
        )
        .unwrap();
        let ctx = Ctx::with(home, pacer_home, HashMap::new(), 1.0);
        assert!(
            limits_check(&ctx, json!({"refresh": true}), json!({}))
                .await
                .is_err()
        );
        assert!(
            routing_status(&ctx, json!({"refresh": true}), json!({}))
                .await
                .is_err()
        );
        let parts = || -> OpFuture<'static> { Box::pin(async { Ok(json!({"providers": []})) }) };
        let error = routing_route(
            &ctx,
            json!({"kind": "nope", "goal": 1, "repo": ""}),
            parts(),
        )
        .await
        .unwrap_err();
        assert_eq!(
            error.message,
            "kind: Invalid option: expected one of \"boilerplate\"|\"tests\"|\"docs\"|\"rename\"|\"migration\"|\"feature\"|\"debug\"|\"refactor\"|\"performance\"|\"unfamiliar-code\"|\"research\"; goal: Invalid input: expected string, received number; repo: Too small: expected string to have >=1 characters"
        );
        let route = routing_route(&ctx, json!({"extra": true}), parts())
            .await
            .unwrap();
        assert_eq!(route["kind"], Value::Null);
        assert_eq!(route["uncertain"], json!([]));
        let error = routing_route(&ctx, json!({"repo": "not/registered"}), parts())
            .await
            .unwrap_err();
        assert_eq!(
            error.message,
            "repo must be an absolute path or a registered repo key"
        );
    }

    #[tokio::test]
    async fn route_classifies_goals_excludes_hosts_and_reports_difficulty_issues() {
        let (_dir, ctx) = route_ctx(LOCAL_HOSTED);
        let row = |id: &str, account: &str| {
            json!({"id": id, "account": account, "usage": "quota", "windows": [], "binding": null,
                "verdict": "AHEAD", "installed": true, "stale": false,
                "eligibility": {"state": "eligible", "reasons": [], "evaluatedAt": 1, "validUntil": null,
                    "evidenceAgeS": null, "availability": "ready", "budget": "permitted", "spendingRisk": "unknown"}})
        };
        let parts = || -> OpFuture<'static> {
            let parts = json!({"providers": [row("claude-code", "claude"), row("codex", "codex"),
                row("codex@devbox", "codex")]});
            Box::pin(async move { Ok(parts) })
        };
        let route = routing_route(&ctx, json!({"goal": "fix the flaky parser"}), parts())
            .await
            .unwrap();
        assert_eq!(route["kind"], "debug");
        let route = routing_route(&ctx, json!({"goal": "ponder"}), parts())
            .await
            .unwrap();
        assert_eq!(route["kind"], Value::Null);
        let excluded = route["excluded"].as_array().unwrap();
        let remote = excluded.iter().find(|e| e["id"] == "codex@devbox").unwrap();
        assert_eq!(remote["reason"], "remote hosts not available");
        let error = routing_route(&ctx, json!({"difficulty": "hard"}), parts())
            .await
            .unwrap_err();
        assert_eq!(
            error.message,
            "difficulty: Invalid option: expected one of \"simple\"|\"standard\"|\"complex\""
        );
    }

    const LOCAL_HOSTED: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nhosts:\n  devbox: {ssh: devbox, repos: {}}\nrunners:\n  claude-code: {}\n  codex: {}\n  codex@devbox: {}\n";

    #[test]
    fn retry_id_errors_match_the_zod_schema() {
        let message = |params: Value| parse_retry_id(&params).unwrap_err().message;
        let undefined = "id: Invalid input: expected string, received undefined";
        assert_eq!(message(json!({})), undefined);
        assert_eq!(message(Value::Null), undefined);
        assert_eq!(
            message(json!({"id": 1})),
            "id: Invalid input: expected string, received number"
        );
        assert_eq!(
            message(json!([])),
            "params: Invalid input: expected object, received array"
        );
        assert_eq!(
            message(json!({"id": ""})),
            "id: Too small: expected string to have >=1 characters"
        );
        assert_eq!(
            message(json!({"id": "x".repeat(129)})),
            "id: Too big: expected string to have <=128 characters"
        );
        assert_eq!(
            parse_retry_id(&json!({"id": "t", "extra": 1})).unwrap(),
            "t"
        );
    }

    #[tokio::test]
    async fn retry_options_forward_for_policy_or_unloadable_strategy() {
        let dir = tempdir().unwrap();
        let pacer_home = dir.path().join(".pacer");
        std::fs::create_dir_all(&pacer_home).unwrap();
        let ctx = Ctx::with(dir.path().into(), pacer_home.clone(), HashMap::new(), 1.0);
        assert!(task_retry_options_stays_forwarded(&ctx));
        let local = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  claude-code: {}\n  codex: {}\n";
        std::fs::write(pacer_home.join("strategy.yaml"), local).unwrap();
        assert!(!task_retry_options_stays_forwarded(&ctx));
        let policy = pacer_home.join("project-strategies.json");
        std::fs::write(&policy, "{}").unwrap();
        assert!(task_retry_options_stays_forwarded(&ctx));
        std::fs::write(&policy, r#"{"version":1,"projects":{}}"#).unwrap();
        assert!(!task_retry_options_stays_forwarded(&ctx));
        std::fs::remove_file(&policy).unwrap();
        std::fs::create_dir(&policy).unwrap();
        assert!(task_retry_options_stays_forwarded(&ctx));
        std::fs::remove_dir(&policy).unwrap();
        let accounts = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nhosts:\n  devbox: {ssh: devbox, repos: {}}\nrunners:\n  claude-code: {}\n";
        std::fs::write(pacer_home.join("strategy.yaml"), accounts).unwrap();
        assert!(!task_retry_options_stays_forwarded(&ctx));
        let remote = format!("{accounts}  codex@devbox: {{}}\n");
        std::fs::write(pacer_home.join("strategy.yaml"), remote).unwrap();
        assert!(load_strategy(&pacer_home).is_ok());
        // A host runner is excluded natively ("remote hosts not available").
        assert!(!task_retry_options_stays_forwarded(&ctx));
        let missing = task_retry_options(&ctx, json!({"id": "t-20990101-000000-abcd"}), {
            Box::pin(async { Ok(json!({})) })
        })
        .await
        .unwrap_err();
        assert_eq!(missing.code, Code::UnknownTask);
        assert_eq!(missing.message, "unknown task t-20990101-000000-abcd");
    }

    fn route_ctx(strategy: &str) -> (tempfile::TempDir, Ctx) {
        let dir = tempdir().unwrap();
        let pacer_home = dir.path().join(".pacer");
        std::fs::create_dir_all(&pacer_home).unwrap();
        std::fs::write(pacer_home.join("strategy.yaml"), strategy).unwrap();
        let ctx = Ctx::with(dir.path().into(), pacer_home, HashMap::new(), 1.0);
        (dir, ctx)
    }

    #[test]
    fn retry_options_fail_closed_when_the_snapshot_strategy_does_not_parse() {
        let strategy = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  c: {kind: cursor}\nrunners:\n  claude-code: {}\n  cursor: {}\n";
        let (_dir, ctx) = route_ctx(strategy);
        let broken = json!({
            "strategy": {"path": "/pacer/strategy.yaml", "name": "default", "text": ": : not a strategy ["},
            "providers": [{"id": "cursor", "account": "c"}, {"id": "claude-code", "account": "claude"}],
        });
        // The disk strategy still decides: cursor is refused, claude-code is untouched.
        let mut parts = broken.clone();
        apply_build_exclusions(&ctx, &mut parts).unwrap();
        assert_eq!(
            parts["providers"][0]["unavailableReason"],
            "cursor ACP not verified in this build"
        );
        assert!(parts["providers"][1].get("unavailableReason").is_none());
        // With no readable strategy anywhere, refuse instead of offering everything.
        std::fs::write(ctx.pacer_home.join("strategy.yaml"), ": : [").unwrap();
        let mut parts = broken;
        let error = apply_build_exclusions(&ctx, &mut parts).unwrap_err();
        assert_eq!(error.code, Code::InvalidInput);
        assert!(parts["providers"][0].get("unavailableReason").is_none());
    }

    /// The parts' strategy snapshot wins over a reload: the passed text decides
    /// even when the file on disk changed after the TypeScript read, and a core
    /// without the snapshot field falls back to the host's own read.
    #[test]
    fn parts_strategy_uses_the_snapshot_text_and_falls_back_to_disk() {
        let (_dir, ctx) = route_ctx(
            "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\n",
        );
        let snapshot = json!({
            "strategy": {
                "path": "/pacer/strategy.yaml",
                "name": "default",
                "text": "planner: codex\naccounts:\n  codex: {kind: codex}\nrunners:\n  codex: {}\n",
            }
        });
        assert_eq!(
            parts_strategy(&ctx, &snapshot).unwrap()["runners"]["codex"]["agent"],
            "codex"
        );
        // Missing snapshot: the host's own read.
        assert_eq!(
            parts_strategy(&ctx, &json!({})).unwrap()["runners"]["claude-code"]["agent"],
            "claude-code"
        );
    }

    const LOCAL: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  claude-code: {}\n  codex: {}\n";

    #[test]
    fn routing_route_forwards_relative_repos_only_and_answers_goals_hosts_and_difficulty() {
        let (_dir, ctx) = route_ctx(LOCAL);
        assert!(!routing_route_stays_forwarded(
            &ctx,
            &json!({"goal": "add tests", "difficulty": "complex"})
        ));
        assert!(routing_route_stays_forwarded(
            &ctx,
            &json!({"repo": "not/registered"})
        ));
        assert!(!routing_route_stays_forwarded(
            &ctx,
            &json!({"repo": "/tmp/x"})
        ));
        assert!(!routing_route_stays_forwarded(
            &ctx,
            &json!({"goal": "", "repo": ""})
        ));
        assert!(!routing_route_stays_forwarded(
            &ctx,
            &json!({"kind": "tests"})
        ));
        let policy = ctx.pacer_home.join("project-strategies.json");
        std::fs::write(&policy, "not json").unwrap();
        assert!(routing_route_stays_forwarded(
            &ctx,
            &json!({"repo": "/tmp/x"})
        ));
        assert!(!routing_route_stays_forwarded(&ctx, &json!({})));
        std::fs::remove_file(&policy).unwrap();
        let hosts = "hosts:\n  devbox: {ssh: devbox, repos: {}}\n";
        std::fs::write(
            ctx.pacer_home.join("strategy.yaml"),
            format!("{LOCAL}{hosts}"),
        )
        .unwrap();
        assert!(!routing_route_stays_forwarded(&ctx, &json!({})));
        let remote = format!("{LOCAL}  codex@devbox: {{}}\n{hosts}");
        std::fs::write(ctx.pacer_home.join("strategy.yaml"), remote).unwrap();
        assert!(load_strategy(&ctx.pacer_home).is_ok());
        assert!(!routing_route_stays_forwarded(&ctx, &json!({})));
    }

    #[test]
    fn routes_and_retry_options_forward_unless_rust_loads_the_strategy_bun_loads() {
        let (dir, ctx) = route_ctx(LOCAL);
        let home = &ctx.pacer_home;
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("local.yaml"), LOCAL).unwrap();
        std::fs::create_dir_all(home.join("strategies")).unwrap();
        std::fs::write(home.join("strategies/local.yaml"), LOCAL).unwrap();
        let absolute = elsewhere.join("local").to_str().unwrap().to_owned();
        // R1: an absolute or `..` name is not a strategy name, so neither loads.
        for (name, rust_loads) in [(absolute.as_str(), false), ("none/../local", false)] {
            std::fs::write(home.join("active"), format!("{name}\n")).unwrap();
            assert_eq!(load_strategy(home).is_ok(), rust_loads, "{name}");
            assert_eq!(
                routing_route_stays_forwarded(&ctx, &json!({})),
                !rust_loads,
                "{name}"
            );
            assert_eq!(
                task_retry_options_stays_forwarded(&ctx),
                !rust_loads,
                "{name}"
            );
        }
        std::fs::write(home.join("active"), "local\n").unwrap();
        assert!(!routing_route_stays_forwarded(&ctx, &json!({})));
        assert!(!task_retry_options_stays_forwarded(&ctx));
        std::fs::remove_file(home.join("strategies/local.yaml")).unwrap();
        assert!(routing_route_stays_forwarded(&ctx, &json!({})));
        assert!(task_retry_options_stays_forwarded(&ctx));
    }

    #[test]
    fn least_loaded_routes_forward_only_while_agent_sessions_are_open() {
        let (_dir, ctx) = route_ctx(&format!("{LOCAL}pacing:\n  balance: least-loaded\n"));
        assert!(!routing_route_stays_forwarded(&ctx, &json!({})));
        let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
        let db = store.connection().unwrap();
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS agent_sessions (id TEXT PRIMARY KEY, record TEXT NOT NULL)",
        )
        .unwrap();
        assert!(!routing_route_stays_forwarded(&ctx, &json!({})));
        db.execute_batch(r#"INSERT INTO agent_sessions VALUES ('a', '{"state":"ended"}')"#)
            .unwrap();
        assert!(!routing_route_stays_forwarded(&ctx, &json!({})));
        db.execute_batch(r#"INSERT INTO agent_sessions VALUES ('b', '{"state":"running"}')"#)
            .unwrap();
        assert!(routing_route_stays_forwarded(&ctx, &json!({})));
    }
}
