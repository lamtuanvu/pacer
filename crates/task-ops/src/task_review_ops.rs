#![allow(clippy::result_large_err)]
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_lifecycle::files_search::executor_session;
use serde_json::Value;

use super::files_search_ops::providers;

/// Executor sessions may review only a child they dispatched through a valid work grant (F4); the
/// native front door only ever handles plain non-work reviews, which an executor may never make.
pub(crate) const TASK_REVIEW_REFUSAL: &str = "PACER_ROLE=executor: executors cannot review their own task; only a child they dispatched this run (use pacer dispatch review).";

/// TypeScript `isExecutorSession`: PACER_ROLE=executor, a cwd inside a pacer task worktree, or an
/// Orca workspace lane. `cwd` is the serving process's working directory.
pub(crate) fn is_executor_session(ctx: &Ctx, cwd: &std::path::Path) -> bool {
    executor_session(ctx, cwd, || providers(ctx))
}

pub fn task_review_stub(_: &Ctx, _: Value) -> OpFuture<'_> {
    Box::pin(async move {
        Err(CoreError::new(
            Code::Unavailable,
            "task review effects bridge unavailable",
        ))
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::collections::HashMap;

    fn ctx(env: &[(&str, &str)]) -> Ctx {
        let home = tempfile::tempdir().unwrap();
        let pacer_home = home.path().join(".pacer");
        let env = env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<HashMap<_, _>>();
        Ctx::with(home.path().into(), pacer_home, env, 1.0)
    }

    /// Parity with TypeScript `isExecutorSession`: an executor is detected by PACER_ROLE **or** by a
    /// cwd inside a pacer task worktree under `<pacerHome>/worktrees` (no env var required).
    #[test]
    fn executor_detection_matches_type_script_for_env_and_cwd() {
        use std::path::Path;
        // Env mode: PACER_ROLE alone marks an executor, whatever the cwd.
        let env_ctx = ctx(&[("PACER_ROLE", "executor")]);
        assert!(is_executor_session(&env_ctx, Path::new("/tmp/unrelated")));
        // Plain sessions are not executors.
        let plain = ctx(&[]);
        assert!(!is_executor_session(&plain, Path::new("/tmp/unrelated")));

        // cwd mode: no env var, but the cwd resolves under <pacerHome>/worktrees/<repo>/<taskId>.
        let dir = tempfile::tempdir().unwrap();
        let pacer_home = dir.path().join(".pacer");
        let cwd = pacer_home
            .join("worktrees")
            .join("repo")
            .join("t-20261106-000000-abcd")
            .join("src");
        let cwd_ctx = Ctx::with(dir.path().into(), pacer_home.clone(), HashMap::new(), 1.0);
        assert!(
            is_executor_session(&cwd_ctx, &cwd),
            "cwd inside a pacer task worktree must classify as an executor"
        );
        // A sibling path under the same pacer home but outside a task worktree is not.
        assert!(!is_executor_session(
            &cwd_ctx,
            &pacer_home.join("worktrees").join("repo")
        ));
    }
}
