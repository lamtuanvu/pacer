//! Admission and scoped authorization for configured host effects.
//! The remote crate executes admitted jobs natively. Legacy bridge entry points stay until
//! cutover. Work grants receive the TypeScript refusal before params, jobs or SSH effects.
#![allow(clippy::result_large_err)]
use pacer_config::strategy::load_strategy;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_lifecycle::hosts;
use pacer_store::{TaskFilter, TaskStore};
use serde_json::{Map, Value, json};
use std::time::Duration;

use crate::runner_ops::{authorize, invalid, params_object, type_name};

/// `TERMINAL_STATES` in `src/tasks/types.ts`.
const TERMINAL: [&str; 6] = [
    "done",
    "partial",
    "failed",
    "limit",
    "stopped",
    "needs_input",
];
/// `localRepo` and `transferred` bound each git read to ten seconds.
const GIT_TIMEOUT: Duration = Duration::from_secs(10);

/// What a front door does with an admitted request.
#[derive(Debug, PartialEq)]
pub enum Admission {
    /// The reply, computed without Core.
    Native(Value),
    /// The reference operation must run in Core.
    Core,
}

/// Ops a front door answers through [`admit`] and, for admitted requests, Core.
pub fn needs_host_effects(op: &str) -> bool {
    matches!(
        op,
        "host.check" | "host.clean" | "host.repo.setup" | "host.terminal"
    )
}

/// Registry entry for ops that run only through [`call`].
pub fn host_effects_stub(_: &Ctx, _: Value) -> OpFuture<'_> {
    Box::pin(async move {
        Err(CoreError::new(
            Code::Unavailable,
            "host effects bridge unavailable",
        ))
    })
}

/// Host effects now answer work-grant refusals natively, as authorizeWorkOperation does.
pub fn host_stays_forwarded(_: &Ctx, _: &str, _: &Value) -> bool {
    false
}

/// Scoped host authorization, before parameter parsing or any local/SSH effect.
/// TypeScript core/work.ts permits no host effect for a work grant, even a live one.
pub fn authorize_host_caller(ctx: &Ctx) -> Result<(), CoreError> {
    let Some(token) = ctx.env.get("PACER_WORK_GRANT").filter(|s| !s.is_empty()) else {
        return authorize(ctx);
    };
    let deny = |message| CoreError::new(Code::NotAllowed, message);
    if token.len() != 68
        || !token.starts_with("pwg_")
        || !token.as_bytes()[4..]
            .iter()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
    {
        return Err(deny("Invalid work grant"));
    }
    use sha2::{Digest, Sha256};
    let hash = hex::encode(Sha256::digest(token.as_bytes()));
    let expired = || deny("Expired or revoked work grant");
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(|_| expired())?;
    let row = store
        .connection()
        .map_err(|_| expired())?
        .query_row(
            "SELECT task_id,attempt,expires,revoked,kind FROM work_grants WHERE hash=?1",
            [&hash],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )
        .map_err(|_| expired())?;
    let task = store
        .read(&row.0)
        .map_err(|_| expired())?
        .ok_or_else(expired)?;
    if row.4 != "work"
        || row.3 != 0
        || row.2 <= ctx.now
        || task["state"] != "running"
        || task["attempts"].as_array().map(|a| a.len() as i64 + 1) != Some(row.1)
    {
        return Err(expired());
    }
    if ctx
        .env
        .get("PACER_TASK_ID")
        .is_some_and(|id| !id.is_empty() && id != &row.0)
    {
        return Err(deny("Credential does not match the task identity"));
    }
    authorize(ctx)?;
    Err(deny("Operation is not allowed by this work grant"))
}

/// `parseOpParams` and the reference operation up to its first Core effect. A strategy or
/// task store Rust cannot read leaves the request to Core, which reports its own error.
pub fn admit(ctx: &Ctx, op: &str, params: &Value) -> Result<Admission, CoreError> {
    use Field::{Bool, Id, NonEmpty, True, Uuid};
    authorize_host_caller(ctx)?;
    let schema: &[(&str, Field)] = match op {
        "host.check" => &[("alias", Id), ("repo", NonEmpty)],
        "host.clean" => &[("alias", Id), ("dry_run", Bool)],
        "host.terminal" => &[("alias", Id), ("request_id", Uuid)],
        "host.repo.setup" => &[
            ("alias", Id),
            ("key", Id),
            ("clone", Bool),
            ("identity", Bool),
            ("consent", True),
        ],
        _ => return Err(CoreError::new(Code::UnknownOp, "unknown operation")),
    };
    let params = parse(params, schema)?;
    let text = |name: &str| params.get(name).and_then(Value::as_str).unwrap_or_default();
    let alias = text("alias");
    let Ok(strategy) = load_strategy(&ctx.pacer_home) else {
        return Ok(Admission::Core);
    };
    let Some(host) = strategy["hosts"].get(alias) else {
        return Err(invalid(format!("unknown host {alias}")));
    };
    match op {
        "host.repo.setup" => {
            let key = text("key").to_lowercase();
            if !hosts::canonical(&key) || host["repos"].get(&key).is_none() {
                return Err(invalid(format!("repo not mapped on {alias}"))
                    .hint("Use a mapped canonical host/owner/repo key."));
            }
            Ok(Admission::Core)
        }
        "host.clean" if params.get("dry_run") == Some(&Value::Bool(true)) => {
            Ok(clean_preview(ctx, alias, host).map_or(Admission::Core, Admission::Native))
        }
        _ => Ok(Admission::Core),
    }
}

/// Dispatch an admitted request; `core` runs the reference operation through the bridge.
pub async fn call(
    ctx: &Ctx,
    op: &str,
    params: Value,
    core: Option<OpFuture<'_>>,
) -> Result<Value, CoreError> {
    match admit(ctx, op, &params)? {
        Admission::Native(reply) => Ok(reply),
        Admission::Core => match core {
            Some(bridge) => bridge.await,
            None => Err(CoreError::new(
                Code::Unavailable,
                "host effects bridge unavailable",
            )),
        },
    }
}

enum Field {
    /// `id`: `z.string().min(1).max(128)`.
    Id,
    /// `z.string().min(1).optional()`.
    NonEmpty,
    /// `z.boolean().optional()`.
    Bool,
    /// `z.literal(true)`.
    True,
    /// `z.uuid().optional()` (`zod_uuid` in `strategy_build_ops`).
    Uuid,
}

/// `def.params.safeParse(params ?? {})` with Zod's issue texts in schema order.
fn parse(params: &Value, schema: &[(&str, Field)]) -> Result<Map<String, Value>, CoreError> {
    let map = params_object(params)?;
    let issues: Vec<String> = schema
        .iter()
        .filter_map(|(name, field)| issue(name, field, map.get(*name)))
        .collect();
    if issues.is_empty() {
        Ok(map)
    } else {
        Err(invalid(issues.join("; ")))
    }
}

fn issue(name: &str, field: &Field, value: Option<&Value>) -> Option<String> {
    match (field, value) {
        (Field::True, Some(Value::Bool(true)))
        | (Field::NonEmpty | Field::Bool | Field::Uuid, None)
        | (Field::Bool, Some(Value::Bool(_))) => None,
        (Field::Uuid, Some(Value::String(text))) if crate::strategy_build_ops::zod_uuid(text) => {
            None
        }
        (Field::True, _) => Some(format!("{name}: Invalid input: expected true")),
        (Field::Uuid, Some(Value::String(_))) => Some(format!("{name}: Invalid UUID")),
        (Field::Id | Field::NonEmpty, Some(Value::String(text))) => {
            match text.encode_utf16().count() {
                0 => Some(too_small(name)),
                n if n > 128 && matches!(field, Field::Id) => Some(format!(
                    "{name}: Too big: expected string to have <=128 characters"
                )),
                _ => None,
            }
        }
        (Field::Id | Field::NonEmpty | Field::Uuid, other) => Some(expected(name, "string", other)),
        (Field::Bool, other) => Some(expected(name, "boolean", other)),
    }
}

fn too_small(name: &str) -> String {
    format!("{name}: Too small: expected string to have >=1 characters")
}

fn expected(name: &str, kind: &str, value: Option<&Value>) -> String {
    let received = value.map_or("undefined", type_name);
    format!("{name}: Invalid input: expected {kind}, received {received}")
}

/// `clean(ctx, alias, {dryRun: true})`: one fate per task this host ran in a new worktree,
/// newest task first. `None` when the task store cannot be read.
fn clean_preview(ctx: &Ctx, alias: &str, host: &Value) -> Option<Value> {
    let tasks = TaskStore::open(&ctx.pacer_home)
        .ok()?
        .list(&TaskFilter::default())
        .ok()?;
    let mut worktrees = Vec::new();
    for task in tasks {
        let run = &task["run"];
        if run["host"] != alias || run["mode"] != "new" {
            continue;
        }
        // A task a workflow review holds is kept (`reviewHolds`); unreadable workflow state holds.
        let eligible = TERMINAL.contains(&task["state"].as_str().unwrap_or(""))
            && ["review", "dismissed", "resolved"]
                .iter()
                .any(|key| truthy(&task[*key]))
            && !pacer_repos::review_holds(&ctx.pacer_home, &task).unwrap_or(true);
        let received = eligible && transferred(&task);
        // A removable preview also needs the task's local checkout mapped on the host.
        let origin = if received && truthy(&run["remoteWorktree"]) && truthy(&run["remoteDir"]) {
            git(&task, &["remote", "get-url", "origin"])
                .map(|stdout| js_trim(&stdout).to_owned())
                .unwrap_or_default()
        } else {
            String::new()
        };
        let mut transfers = Map::new();
        transfers.insert(
            task["id"].as_str().unwrap_or("").into(),
            Value::Bool(received),
        );
        let preview = hosts::clean(&json!({
            "alias": alias, "host": host, "dryRun": true, "tasks": [task],
            "transferred": transfers, "local": {"origin": origin},
        }));
        worktrees.extend(
            preview["worktrees"]
                .as_array()
                .into_iter()
                .flatten()
                .cloned(),
        );
    }
    Some(json!({ "worktrees": worktrees }))
}

/// `transferred` in `src/remote/transfer.ts`: the task's received head is still the local
/// result branch.
pub fn transferred(task: &Value) -> bool {
    let run = &task["run"];
    if !truthy(&run["transferredHead"]) {
        return false;
    }
    let id = task["id"].as_str().unwrap_or("");
    let branch = if task["executorProvider"] == "pacer-exec-direct" {
        let intent = &task["remoteTransferIntent"];
        let same = |key: &str, actual: Option<&Value>| strict_equal(intent.get(key), actual);
        let retry = js_string(run.get("attempt")).map(|attempt| format!("pacer/{id}-r{attempt}"));
        match intent.get("branch").and_then(Value::as_str) {
            Some(branch)
                if truthy(intent)
                    && same("attempt", run.get("attempt"))
                    && same("providerId", task.get("executorProvider"))
                    && same("dir", run.get("dir"))
                    && same("startedAt", run.get("startedAt"))
                    && (branch == format!("pacer/{id}") || Some(branch) == retry.as_deref()) =>
            {
                branch.to_owned()
            }
            _ => return false,
        }
    } else {
        format!("pacer/{id}")
    };
    let reference = format!("refs/heads/{branch}");
    git(task, &["rev-parse", "--verify", &reference])
        .is_some_and(|stdout| run["transferredHead"].as_str() == Some(js_trim(&stdout)))
}

/// Stdout of `ctx.run(["git", "-C", task.brief.repo, ...args], 10000)` when it exits 0.
fn git(task: &Value, args: &[&str]) -> Option<String> {
    let repo = task["brief"]["repo"].as_str()?;
    match pacer_repos::git_read_unmarked(repo, args, GIT_TIMEOUT)? {
        (0, stdout) => Some(stdout),
        _ => None,
    }
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// JavaScript truthiness of a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `a === b` for JSON values, where a missing field is `undefined` and objects are never
/// identical.
fn strict_equal(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(Value::Number(a)), Some(Value::Number(b))) => a.as_f64() == b.as_f64(),
        (Some(a @ (Value::Null | Value::Bool(_) | Value::String(_))), Some(b)) => a == b,
        _ => false,
    }
}

/// A template literal's text for a scalar JSON value.
fn js_string(value: Option<&Value>) -> Option<String> {
    Some(match value {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => ryu_js::Buffer::new()
            .format(n.as_f64().unwrap_or(f64::NAN))
            .to_owned(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(_) | Value::Object(_)) => return None,
    })
}

#[cfg(test)]
mod tests;
