//! Native `session.agent.list` / `session.agent.get`.
#![allow(clippy::result_large_err)]
use pacer_foundation::Ctx;
use pacer_foundation::api::{Code, CoreError};
use pacer_lifecycle::files_search::executor_session;
use pacer_sessions::agents;
use serde_json::Value;
use std::path::Path;

/// TypeScript `human()` (`src/session/agents.ts`): `isExecutorSession` also covers a working
/// directory inside a pacer task worktree or an Orca worktree. `pacer-sessions` (layer 3) cannot
/// reach that helper in `pacer-lifecycle`, so the check lives here in the op layer.
fn require_human(ctx: &Ctx, cwd: &Path) -> Result<(), CoreError> {
    if executor_session(ctx, cwd, || crate::terminal_ops::providers(ctx)) {
        return Err(CoreError::new(
            Code::NotAllowed,
            "Executor sessions cannot manage interactive agents",
        ));
    }
    Ok(())
}

fn current_dir() -> std::path::PathBuf {
    std::env::current_dir().unwrap_or_default()
}

pub fn list(ctx: &Ctx, params: &Value) -> Result<Value, CoreError> {
    list_in(ctx, params, &current_dir())
}

pub fn get(ctx: &Ctx, params: &Value) -> Result<Value, CoreError> {
    get_in(ctx, params, &current_dir())
}

/// The handler of every `session.agent.*` operation.
pub async fn call(ctx: &Ctx, op: &str, params: &Value) -> Result<Value, CoreError> {
    crate::lifecycle::authorize(ctx)?;
    crate::lifecycle::validate(op, params)?;
    match op {
        "session.agent.list" => return list(ctx, params),
        "session.agent.get" => return get(ctx, params),
        _ => require_human(ctx, &current_dir())?,
    }
    match op.rsplit('.').next().unwrap_or_default() {
        "create" => crate::agent_sessions::create(ctx, params).await,
        action => crate::agent_sessions::change(ctx, params, action).await,
    }
}

fn list_in(ctx: &Ctx, params: &Value, cwd: &Path) -> Result<Value, CoreError> {
    require_human(ctx, cwd)?;
    let task = params.get("task_id").and_then(Value::as_str);
    let rows = agents::list_agent_sessions(ctx, task)?;
    Ok(Value::Array(rows))
}

fn get_in(ctx: &Ctx, params: &Value, cwd: &Path) -> Result<Value, CoreError> {
    require_human(ctx, cwd)?;
    let task = params
        .get("task_id")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("task_id"))?;
    let id = params
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("id"))?;
    agents::get_agent_session(ctx, task, id)
}

fn invalid(field: &str) -> CoreError {
    CoreError::new(
        pacer_foundation::api::Code::InvalidInput,
        format!("{field}: Invalid input: expected string, received undefined"),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ctx(home: &Path) -> Ctx {
        let mut env = std::collections::HashMap::new();
        env.insert("PATH".to_owned(), "/usr/bin:/bin".to_owned());
        Ctx::with(home.to_path_buf(), home.join(".pacer"), env, 1.0)
    }

    #[test]
    fn worktree_cwd_is_an_executor_for_list_and_get() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        let cwd = dir
            .path()
            .join(".pacer/worktrees/repo-0123abcd/t-20261027-120000-abcd");
        let want = "Executor sessions cannot manage interactive agents";
        let list = list_in(&ctx, &json!({}), &cwd).unwrap_err();
        assert_eq!((list.code, list.message.as_str()), (Code::NotAllowed, want));
        let get = get_in(&ctx, &json!({"task_id": "t", "id": "x"}), &cwd).unwrap_err();
        assert_eq!((get.code, get.message.as_str()), (Code::NotAllowed, want));
        // A plain directory is not refused by the role check.
        assert!(list_in(&ctx, &json!({}), dir.path()).is_ok());
    }
}
