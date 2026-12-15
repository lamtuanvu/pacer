//! `task.clean`: the manual sweep `pacer clean` runs (`clean` in `src/tasks/cleanup.ts`). It
//! removes the worktrees of settled, reviewed, dismissed or resolved tasks, keeps their branches,
//! and with `dry_run` reports what would go and the bytes each worktree holds (FIX19). The work
//! is `pacer_cleanup::clean`; this adapter only checks the params and moves the sweep off the
//! async runtime.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

use pacer_cleanup::sweep::{CleanOpts, CleanResult};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_task_ops::lifecycle_ops::{invalid, object, type_name};
use serde_json::{Map, Value, json};

fn flag(params: &Map<String, Value>, name: &str) -> Result<bool, CoreError> {
    match params.get(name) {
        None => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(other) => Err(invalid(format!(
            "{name}: Invalid input: expected boolean, received {}",
            type_name(other)
        ))),
    }
}

/// The reply: `removed` and `kept` as the TypeScript sweep returned them, then the additive
/// `worktree_bytes` (`{id, bytes}` for each worktree removed or, on a dry run, removable).
pub(crate) fn result_json(result: &CleanResult) -> Value {
    json!({
        "removed": result.removed,
        "kept": result.kept.iter().map(|k| json!({"id": k.id, "reason": k.reason})).collect::<Vec<_>>(),
        "worktree_bytes": result.worktree_bytes.iter().map(|(id, bytes)| json!({"id": id, "bytes": bytes})).collect::<Vec<_>>(),
    })
}

/// `task.clean` stays forwarded while a settled task ran on a remote host: this service does not
/// clean a remote worktree yet (S5), the TypeScript core does. An unreadable store forwards too.
pub fn task_clean_stays_forwarded(ctx: &Ctx, op: &str) -> bool {
    op == "task.clean" && pacer_cleanup::remote_work_present(&ctx.pacer_home).unwrap_or(true)
}

pub fn task_clean(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let params = if params.is_null() { json!({}) } else { params };
        let p = object(&params)?;
        let opts = CleanOpts {
            dry_run: flag(p, "dry_run")?,
            force: flag(p, "force")?,
        };
        let ctx = ctx.clone();
        let result = tokio::task::spawn_blocking(move || pacer_cleanup::sweep::clean(&ctx, opts))
            .await
            .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
        Ok(result_json(&result))
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use pacer_cleanup::sweep::Kept;

    #[test]
    fn the_reply_keeps_the_typescript_keys_first() {
        let result = CleanResult {
            removed: vec!["t_1".into()],
            kept: vec![Kept {
                id: "t_2".into(),
                reason: "dirty".into(),
            }],
            worktree_bytes: vec![("t_1".into(), 42)],
        };
        let reply = result_json(&result);
        assert_eq!(
            reply.to_string(),
            r#"{"removed":["t_1"],"kept":[{"id":"t_2","reason":"dirty"}],"worktree_bytes":[{"id":"t_1","bytes":42}]}"#
        );
    }

    #[test]
    fn flags_must_be_booleans() {
        let params = json!({"dry_run": "yes"});
        let error = flag(params.as_object().unwrap(), "dry_run").unwrap_err();
        assert_eq!(
            error.message,
            "dry_run: Invalid input: expected boolean, received string"
        );
        assert!(!flag(&Map::new(), "force").unwrap_or(true));
    }
}
