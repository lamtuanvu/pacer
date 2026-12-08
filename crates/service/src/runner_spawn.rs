//! Native detached `_run` launcher used by the supervision loop.
//!
//! The spawn plan is built by `pacer_lifecycle` so the Rust owner and the
//! TypeScript launcher agree on argv, environment, log path and detachment.
//! Spawning is effectful and stays in the service: the loop body never holds a
//! lock while it calls `launch`.

use crate::LoopError;
use pacer_foundation::Ctx;
use pacer_lifecycle::{
    RunSpawnLaunchInput, build_run_spawn_plan_for_launch, supervisor_run_spawn_spec,
};
use std::{
    fs::{self, OpenOptions},
    io,
    path::Path,
    process::Stdio,
};

fn other(message: impl std::fmt::Display) -> LoopError {
    LoopError::other(message.to_string())
}

fn open_runner_log(path: &Path) -> io::Result<std::fs::File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
        }
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// Synchronous twin of [`launch`] for callers that run inside a drain's SQLite
/// reservation (a Tokio await there would hold a lock across a yield).
///
/// A test sets `PACER_TEST_SPAWN_RECORDER` to record the id instead of spawning.
pub fn launch_sync(
    ctx: &Ctx,
    self_command: &[String],
    task_id: &str,
    lease: &str,
) -> Result<Option<u32>, LoopError> {
    if let Some(path) = ctx.env.get("PACER_TEST_SPAWN_RECORDER") {
        use std::io::Write;
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut recorder = options.open(path).map_err(other)?;
        writeln!(recorder, "{task_id}").map_err(other)?;
        return Ok(Some(std::process::id()));
    }
    let (program, prefix) = self_command
        .split_first()
        .ok_or_else(|| LoopError::other("runner self command is empty"))?;
    let plan = build_run_spawn_plan_for_launch(RunSpawnLaunchInput {
        exec_path: program,
        argv1: prefix.first().map(String::as_str),
        home: &ctx.home,
        pacer_home: &ctx.pacer_home,
        base_env: &ctx.env,
        task_id,
        admitted_lease: Some(lease),
    })
    .map_err(other)?;
    let spec = supervisor_run_spawn_spec(&plan).map_err(other)?;
    let (program, pre) = spec
        .argv
        .split_first()
        .ok_or_else(|| LoopError::other("run spawn argv is empty"))?;
    let mut env = spec.env;
    env.remove("PACER_RUN_GRANT");
    if env.get("PACER_ROLE").map(String::as_str) == Some("orchestrator") {
        env.remove("PACER_ROLE");
    }
    let log = open_runner_log(&spec.log_path).map_err(other)?;
    let stderr = log.try_clone().map_err(other)?;
    let mut command = std::process::Command::new(program);
    command
        .args(pre)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(stderr));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let child = command.spawn().map_err(other)?;
    Ok(Some(child.id()))
}

/// Spawn one detached `_run` child and return its pid.
///
/// `self_command` is the service's own command (the supervision worker used its
/// parent's, never its own argv[1]). A test sets `PACER_TEST_SPAWN_RECORDER` to
/// record the task id instead of spawning.
pub async fn launch(
    ctx: &Ctx,
    self_command: &[String],
    task_id: &str,
    lease: &str,
) -> Result<Option<u32>, LoopError> {
    if let Some(path) = ctx.env.get("PACER_TEST_SPAWN_RECORDER") {
        use std::io::Write;
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut recorder = options.open(path).map_err(other)?;
        writeln!(recorder, "{task_id}").map_err(other)?;
        return Ok(Some(std::process::id()));
    }

    let (program, prefix) = self_command
        .split_first()
        .ok_or_else(|| LoopError::other("runner self command is empty"))?;
    let plan = build_run_spawn_plan_for_launch(RunSpawnLaunchInput {
        exec_path: program,
        argv1: prefix.first().map(String::as_str),
        home: &ctx.home,
        pacer_home: &ctx.pacer_home,
        base_env: &ctx.env,
        task_id,
        admitted_lease: Some(lease),
    })
    .map_err(other)?;
    let spec = supervisor_run_spawn_spec(&plan).map_err(other)?;
    let (program, pre) = spec
        .argv
        .split_first()
        .ok_or_else(|| LoopError::other("run spawn argv is empty"))?;

    // The runner re-issues its grant into the agent env: a door grant or an
    // orchestrator role must not leak into the child (src/tasks/api.ts:168-171).
    let mut env = spec.env;
    env.remove("PACER_RUN_GRANT");
    if env.get("PACER_ROLE").map(String::as_str) == Some("orchestrator") {
        env.remove("PACER_ROLE");
    }

    let log = open_runner_log(&spec.log_path).map_err(other)?;
    let stderr = log.try_clone().map_err(other)?;
    let mut command = tokio::process::Command::new(program);
    command
        .args(pre)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(stderr))
        .kill_on_drop(false);
    #[cfg(unix)]
    command.process_group(0);

    let child = command.spawn().map_err(other)?;
    Ok(child.id())
}
