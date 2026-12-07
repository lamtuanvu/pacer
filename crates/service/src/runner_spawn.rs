use crate::LoopError;
use pacer_foundation::Ctx;
use pacer_lifecycle::{RunSpawnLaunchInput, build_run_spawn_plan_for_launch};
use std::fs::{self, OpenOptions};
use std::process::Stdio;

/// Spawn a detached `_run` process for `task_id` using the guarded lifecycle plan.
/// Returns the child PID when a process was spawned.
pub fn launch(
    ctx: &Ctx,
    task_id: &str,
    admitted_lease: Option<&str>,
) -> Result<Option<u32>, LoopError> {
    let exec = std::env::current_exe()
        .map_err(|e| LoopError::Other(format!("resolve current exe: {e}")))?;
    let exec_path = exec.to_string_lossy();
    let argv1 = std::env::args().nth(1);
    let plan = build_run_spawn_plan_for_launch(RunSpawnLaunchInput {
        exec_path: &exec_path,
        argv1: argv1.as_deref(),
        home: &ctx.home,
        pacer_home: &ctx.pacer_home,
        base_env: &ctx.env,
        task_id,
        admitted_lease,
    })
    .map_err(|e| LoopError::Other(e.to_string()))?;

    if let Some(parent) = plan.log_path.parent() {
        fs::create_dir_all(parent).map_err(|e| LoopError::Other(e.to_string()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&plan.log_path)
        .map_err(|e| LoopError::Other(e.to_string()))?;
    let log_err = log
        .try_clone()
        .map_err(|e| LoopError::Other(e.to_string()))?;

    let mut cmd = std::process::Command::new(&plan.argv[0]);
    cmd.args(&plan.argv[1..])
        .env_clear()
        .envs(plan.env.iter())
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let child = cmd.spawn().map_err(|e| LoopError::Other(e.to_string()))?;
    Ok(Some(child.id()))
}
