//! The fixed first delegation (`src/onboarding/try.ts`). No task runner of its own:
//! the host submits through the normal admission path, including project policy.
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
    lock::{LockOptions, with_lock_async},
};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

const README: &str = "# Your first pacer delegation\n\npacer connects a planner with your available executors.\nThe planner decides what to do and reviews the result.\nExecutors carry out focused tasks from a written brief.\npacer ranks executors using routing rules and available budgets.\nThis scratch repository is a safe place to try that workflow.\nIts README is the input for a tiny documentation task.\nThe executor will summarize it in SUMMARY.md.\nAn acceptance command checks that the summary exists.\nYou can follow the task in pacer and inspect its diff.\nAccept or reject the result to complete your first review.\nFor future work, give your planner a goal and let it delegate.\n";

pub type Submit = for<'a> fn(&'a Ctx, Value) -> OpFuture<'a>;

async fn git(ctx: &Ctx, repo: &Path, args: &[&str]) -> Result<(), CoreError> {
    let mut child = tokio::process::Command::new("git")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-C",
        ])
        .arg(repo)
        .args(args)
        .env_clear()
        .envs(&ctx.env)
        .env("HOME", &ctx.home)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| crate::invalid(e.to_string()))?;
    let status = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
    match status {
        Ok(Ok(status)) if status.success() => Ok(()),
        _ => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(crate::invalid(
                "Could not create the first delegation repository",
            ))
        }
    }
}

pub fn try_delegation(ctx: &Ctx, params: Value, submit: Submit) -> OpFuture<'_> {
    Box::pin(async move {
        if pacer_doctor::ops::executor_session(ctx) {
            return Err(CoreError::new(
                Code::NotAllowed,
                "PACER_ROLE=executor: executors cannot delegate onward; work from your brief.",
            ));
        }
        crate::params_object(&params)?;
        let options = LockOptions {
            timeout: Duration::ZERO,
            ..Default::default()
        };
        with_lock_async(ctx, "onboarding-try", options, || async {
            let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home).map_err(|e| crate::invalid(e.to_string()))?;
            let status = pacer_status::compute::compute_status(ctx, &strategy, &Default::default(), crate::facts::runtime()).await?;
            let route = pacer_engine::status::rank_route(&json!({"strategy": strategy, "providers": status["providers"], "kind": "docs", "policy": status["policy"]}));
            let executor = route["ranked"][0]["id"].as_str().ok_or_else(|| CoreError::new(Code::UnknownExecutor, "Add an executor first").hint("Run pacer runner add"))?.to_owned();
            let root = ctx.pacer_home.join("onboarding");
            std::fs::DirBuilder::new().recursive(true).create(&root).map_err(|e| crate::invalid(e.to_string()))?;
            #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).map_err(|e| crate::invalid(e.to_string()))?; }
            let repo = tempfile::Builder::new().prefix(&format!("try-{}-", (ctx.now * 1000.0).floor() as i64)).tempdir_in(&root).map_err(|e| crate::invalid(e.to_string()))?.keep();
            pacer_foundation::fsutil::write_private(&repo.join("README.md"), README.as_bytes()).map_err(|e| crate::invalid(e.to_string()))?;
            git(ctx, &repo, &["init", "-q", "-b", "main"]).await?;
            git(ctx, &repo, &["add", "README.md"]).await?;
            git(ctx, &repo, &["-c", "user.name=pacer", "-c", "user.email=pacer@localhost", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "Initialize first delegation"]).await?;
            let task = submit(ctx, json!({"repo": repo, "source": "onboarding", "kind": "docs", "worktree": "current", "timeout_min": 15, "goal": "Summarize README.md in three bullet points into SUMMARY.md", "acceptance": "test -s SUMMARY.md"})).await?;
            Ok(json!({"task_id": task["task_id"], "executor": executor, "repo": repo}))
        }).await.map_err(|e| match e {
            pacer_foundation::lock::LockError::Timeout(_) => CoreError::new(Code::Conflict, "A first delegation is already starting"),
            other => CoreError::new(Code::Internal, other.to_string()),
        })?
    })
}
