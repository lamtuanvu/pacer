//! P5c/P5d status ops that compose from usage-broker injections. Project policy reads
//! `project-strategies.json` and the repository registry natively; a `goal` runs the local
//! `rules` classifier, host runners use native `remoteExclusion`, and least-loaded counts
//! live agent sessions. Only `task.retry_options` keeps a residual forward.
#![allow(clippy::result_large_err)]
use pacer_config::strategy::load_strategy;
use pacer_config_ops::strategy_load::native_load;
use pacer_dispatch_ops::policy::{
    agent_session_slot_use, policy_error, policy_needs_core, policy_repo, require_policy_identity,
};
use pacer_engine::{
    balance::{balance_by_load, with_agent_sessions},
    usage_broker,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_lifecycle::{project_selection, read_project_strategies};
use pacer_read_model::retry;
use pacer_store::{TaskFilter, TaskStore};
use serde_json::{Map, Value, json};

use crate::route_remote::{remote_exclusion, rules_kind};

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

/// TypeScript's remote eligibility (`remoteExclusion`) applies to runners on a host.
fn has_host_runner(strategy: &Value) -> bool {
    strategy["runners"]
        .as_object()
        .is_some_and(|runners| runners.values().any(|r| r["host"].is_string()))
}

/// The active strategy when Rust and Bun load the same file alike. Rust resolves an absolute
/// or dotted active name to another file than Node's `path.join`, so `load_strategy` alone
/// may read a strategy without TypeScript's host runners.
fn native_strategy(ctx: &Ctx) -> Option<Value> {
    native_load(&ctx.pacer_home).and_then(Result::ok)
}

/// `task.retry_options` forwards for a strategy Rust does not load as Bun does, any runner on a
/// host (remote eligibility) and a project policy only TypeScript reads.
pub fn task_retry_options_stays_forwarded(ctx: &Ctx) -> bool {
    native_strategy(ctx).is_none_or(|strategy| has_host_runner(&strategy)) || policy_needs_core(ctx)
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

/// `{kind: z.enum(KINDS).optional(), goal, repo: z.string().min(1).optional()}`: unknown keys
/// are stripped, and every issue is reported in schema order.
fn parse_route_params(
    params: &Value,
) -> Result<(Value, Option<String>, Option<String>), CoreError> {
    let empty = Map::new();
    let map = match params {
        Value::Null => &empty,
        other => object(other)?,
    };
    let mut issues = Vec::new();
    let kind = match map.get("kind") {
        None => Value::Null,
        Some(Value::String(kind)) if TASK_KINDS.contains(&kind.as_str()) => json!(kind),
        Some(_) => {
            let kinds: Vec<_> = TASK_KINDS.iter().map(|k| format!("\"{k}\"")).collect();
            issues.push(format!(
                "kind: Invalid option: expected one of {}",
                kinds.join("|")
            ));
            Value::Null
        }
    };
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
    if !issues.is_empty() {
        return Err(invalid(issues.join("; ")));
    }
    Ok((kind, repo, goal))
}

fn internal(error: impl ToString) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}

/// `routing.route`: project policy for `repo`, the local `rules` classifier when `kind` is
/// null and a goal was supplied, native remote exclusion of host runners, and
/// `balanceByLoad` over slot-holding tasks and live agent sessions under least-loaded.
/// Policy refusals precede the status read, as in TypeScript, and rows and runners stay in
/// one strategy: the snapshot the parts were computed against wins over a reload (see
/// `parts_strategy`).
pub async fn routing_route(
    ctx: &Ctx,
    params: Value,
    parts: OpFuture<'_>,
) -> Result<Value, CoreError> {
    let (mut kind, repo, goal) = parse_route_params(&params)?;
    // TypeScript only classifies when `kind === null` (`routing.ts:27`), so an explicit
    // kind never calls the classifier and a goal cannot override it.
    if kind.is_null()
        && let Some(goal) = goal.as_deref()
        && let Some(k) = rules_kind(goal, None)
    {
        kind = json!(k);
    }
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
    let mut parts = parts.await?;
    // Rows and runners stay in one strategy: the snapshot the parts were
    // computed against wins over a reload (see `parts_strategy`).
    let strategy = parts_strategy(ctx, &parts)?;
    // `remoteExclusion` runs before ranking, as in TypeScript, and marks each host runner
    // with the same reason the broker's provider row would carry.
    let mut excluded: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for provider in parts["providers"].as_array().into_iter().flatten() {
        if let Some(id) = provider["id"].as_str()
            && let Some(reason) = remote_exclusion(ctx, &strategy, id, &parts)
        {
            excluded.insert(id.to_owned(), reason);
        }
    }
    for provider in parts["providers"].as_array_mut().into_iter().flatten() {
        if let Some(reason) = provider["id"].as_str().and_then(|id| excluded.get(id)) {
            provider["unavailableReason"] = json!(reason);
        }
    }
    let selection = policy
        .as_ref()
        .and_then(|(key, projects)| project_selection(&strategy, key, projects));
    let mut route = usage_broker::routing_route(&strategy, &parts, &kind, selection.as_ref());
    if strategy["pacing"]["balance"] == "least-loaded" {
        let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
        let filter = TaskFilter {
            states: Some(SLOT_STATES),
            ..TaskFilter::default()
        };
        let tasks = store.list(&filter).map_err(internal)?;
        let statuses: Map<String, Value> = parts["providers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| Some((p["id"].as_str()?.to_owned(), p.clone())))
            .collect();
        let ranked = route["ranked"].as_array().cloned().unwrap_or_default();
        let use_ = with_agent_sessions(
            &pacer_lifecycle::slot_use(&tasks),
            &agent_session_slot_use(ctx),
        );
        route["ranked"] = json!(balance_by_load(
            &ranked,
            &strategy,
            &use_,
            &Value::Object(statuses),
            |id| pacer_lifecycle::slot_limit(&strategy, id).executor,
        ));
    }
    Ok(route)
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
    let parts = parts.await?;
    retry::retry_options(ctx, &mut store, &task, &parts, selection.as_ref())
        .map_err(read_model_error)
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
    Ok(project_selection(&strategy, key, &projects))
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
            "planner: claude-code\nproviders:\n  claude-code: {}\n",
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
    async fn retry_options_forward_for_policy_remote_or_unloadable_strategy() {
        let dir = tempdir().unwrap();
        let pacer_home = dir.path().join(".pacer");
        std::fs::create_dir_all(&pacer_home).unwrap();
        let ctx = Ctx::with(dir.path().into(), pacer_home.clone(), HashMap::new(), 1.0);
        assert!(task_retry_options_stays_forwarded(&ctx));
        let local = "planner: claude-code\nproviders:\n  claude-code: {}\n  codex: {}\n";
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
        assert!(task_retry_options_stays_forwarded(&ctx));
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

    /// The parts' strategy snapshot wins over a reload: the passed text decides
    /// even when the file on disk changed after the TypeScript read, and a core
    /// without the snapshot field falls back to the host's own read.
    #[test]
    fn parts_strategy_uses_the_snapshot_text_and_falls_back_to_disk() {
        let (_dir, ctx) = route_ctx("planner: claude-code\nproviders:\n  claude-code: {}\n");
        let snapshot = json!({
            "strategy": {
                "path": "/pacer/strategy.yaml",
                "name": "default",
                "text": "planner: codex\nproviders:\n  codex: {}\n",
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

    #[tokio::test]
    async fn a_goal_classifies_only_when_kind_is_null() {
        let (_dir, ctx) = route_ctx(LOCAL);
        let parts = || -> OpFuture<'static> { Box::pin(async { Ok(json!({"providers": []})) }) };
        let route = routing_route(&ctx, json!({"goal": "write tests"}), parts())
            .await
            .unwrap();
        assert_eq!(route["kind"], json!("tests"));
        // An explicit kind neither calls nor overrides the classifier.
        let route = routing_route(
            &ctx,
            json!({"kind": "docs", "goal": "write tests"}),
            parts(),
        )
        .await
        .unwrap();
        assert_eq!(route["kind"], json!("docs"));
        let route = routing_route(&ctx, json!({"goal": "unclear"}), parts())
            .await
            .unwrap();
        assert_eq!(route["kind"], Value::Null);
    }

    #[test]
    fn agent_sessions_hold_slots_for_least_loaded() {
        let (_dir, ctx) = route_ctx(LOCAL);
        let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
        let db = store.connection().unwrap();
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS agent_sessions (id TEXT PRIMARY KEY, record TEXT NOT NULL)",
        )
        .unwrap();
        assert_eq!(
            agent_session_slot_use(&ctx)["byExecutor"]["codex"],
            Value::Null
        );
        db.execute_batch(
            r#"INSERT INTO agent_sessions VALUES ('a', '{"state":"ended","executor":"codex"}')"#,
        )
        .unwrap();
        assert_eq!(
            agent_session_slot_use(&ctx)["byExecutor"]["codex"],
            Value::Null
        );
        db.execute_batch(
            r#"INSERT INTO agent_sessions VALUES ('b', '{"state":"running","executor":"codex"}')"#,
        )
        .unwrap();
        let sessions = agent_session_slot_use(&ctx);
        assert_eq!(sessions["byExecutor"]["codex"], json!(1));
        assert_eq!(sessions["local"], json!(1));
        let merged = with_agent_sessions(
            &json!({"byExecutor": {"codex": 1}, "byHost": {}, "local": 0}),
            &sessions,
        );
        assert_eq!(merged["byExecutor"]["codex"], json!(2));
        assert_eq!(merged["local"], json!(1));
    }
}
