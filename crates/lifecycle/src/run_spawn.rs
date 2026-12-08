//! Detached `_run` launcher plan shared by queue drain, delegate admission and
//! the Rust supervisor. Since M3 B1.1 the native supervisor owns effectful
//! spawn; the plan is still the single contract both runtimes agree on.

use crate::AdmissionError;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Who may execute [`RunSpawnPlan`] today. Since M3 B1.1 the native supervisor
/// spawns `_run` children; the TypeScript core keeps its launcher for the
/// in-process service fallback until B1.4 removes it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunSpawnOwner {
    TypeScriptCore,
    /// Serve-side supervisor spawn, active since M3 B1.1.
    NativeSupervisor,
}

impl RunSpawnOwner {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TypeScriptCore => "typescript_core",
            Self::NativeSupervisor => "native_supervisor",
        }
    }
}

/// Current effectful owner for production `_run` children.
pub const RUN_SPAWN_OWNER: RunSpawnOwner = RunSpawnOwner::NativeSupervisor;

/// Stdio contract for detached `_run` children: stdin ignored, stdout/stderr append
/// to [`RunSpawnPlan::log_path`] (see `spawnRunnerProcess` in `src/tasks/api.ts`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunSpawnStdio {
    DetachedRunnerLog,
}

/// ProcessOwner-facing spawn fields derived from a guarded [`RunSpawnPlan`]. No I/O.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SupervisorRunSpawnSpec {
    pub argv: Vec<String>,
    pub env: HashMap<String, String>,
    pub log_path: PathBuf,
    pub detached: bool,
    pub stdio: RunSpawnStdio,
}

/// Match `selfCommand` in `src/tasks/api.ts`: re-run the script under bun/node,
/// or invoke the compiled binary alone.
pub fn self_command(exec_path: &str, argv1: Option<&str>) -> Vec<String> {
    // A compiled worker's argv[1] is its embedded entrypoint, never a script to pass on.
    let embedded = |s: &str| {
        s.starts_with("/$bunfs/")
            || (s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                && s.get(1..8) == Some(":\\~BUN\\"))
    };
    let script = argv1.filter(|s| {
        (s.ends_with(".ts") || s.ends_with(".js") || s.ends_with(".mjs")) && !embedded(s)
    });
    match script {
        Some(path) => vec![exec_path.to_owned(), path.to_owned()],
        None => vec![exec_path.to_owned()],
    }
}

/// Match `runnerLogPath` in `src/tasks/api.ts`.
pub fn runner_log_path(pacer_home: &Path) -> PathBuf {
    pacer_home.join("logs").join("runner.log")
}

/// argv/env/log contract for `spawn(cmd, [...pre, "_run", taskId], { detached, stdio, env })`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunSpawnPlan {
    pub argv: Vec<String>,
    pub env: HashMap<String, String>,
    pub log_path: PathBuf,
    pub detached: bool,
    pub owner: RunSpawnOwner,
}

impl RunSpawnPlan {
    pub fn task_id(&self) -> Option<&str> {
        self.argv
            .windows(2)
            .find(|w| w[0] == "_run")
            .map(|w| w[1].as_str())
    }
}

/// Drain launch hooks must refuse mismatched task ids before effectful spawn.
pub fn validate_run_spawn_plan(plan: &RunSpawnPlan, task_id: &str) -> Result<(), &'static str> {
    match plan.task_id() {
        Some(id) if id == task_id => Ok(()),
        Some(_) => Err("run spawn plan task id mismatch"),
        None => Err("run spawn plan missing _run task id"),
    }
}

/// Match `launchTaskRunner` lease inheritance before work-sync pins (host must
/// still allocate a lease when neither `admitted_lease` nor env pins apply).
pub fn resolve_launch_admission_lease(
    base_env: &HashMap<String, String>,
    task_id: &str,
    admitted_lease: Option<&str>,
) -> Option<String> {
    if let Some(lease) = admitted_lease {
        return Some(lease.to_owned());
    }
    if base_env.get("PACER_ADMISSION_TASK").map(String::as_str) == Some(task_id) {
        return base_env.get("PACER_ADMISSION_LEASE").cloned();
    }
    None
}

/// Refuse effectful spawn when the plan owner disagrees with [`RUN_SPAWN_OWNER`].
pub fn guard_run_spawn_plan(plan: &RunSpawnPlan) -> Result<(), AdmissionError> {
    let task_id = plan
        .task_id()
        .ok_or_else(|| AdmissionError("run spawn plan missing _run task id".into()))?;
    validate_run_spawn_plan(plan, task_id).map_err(|message| AdmissionError(message.into()))?;
    if plan.owner != RUN_SPAWN_OWNER {
        return Err(AdmissionError("run spawn effect owner mismatch".into()));
    }
    Ok(())
}

/// [`AdmissionState::drain`] launch hooks call this before invoking an injected spawner.
pub fn drain_launch_run_spawn_plan(
    plan: RunSpawnPlan,
    task_id: &str,
) -> Result<RunSpawnPlan, AdmissionError> {
    validate_run_spawn_plan(&plan, task_id).map_err(|message| AdmissionError(message.into()))?;
    guard_run_spawn_plan(&plan)?;
    Ok(plan)
}

pub struct RunSpawnLaunchInput<'a> {
    pub exec_path: &'a str,
    pub argv1: Option<&'a str>,
    pub home: &'a Path,
    pub pacer_home: &'a Path,
    pub base_env: &'a HashMap<String, String>,
    pub task_id: &'a str,
    pub admitted_lease: Option<&'a str>,
}

/// Build and guard a plan using the same lease resolution as `launchTaskRunner`.
pub fn build_run_spawn_plan_for_launch(
    input: RunSpawnLaunchInput<'_>,
) -> Result<RunSpawnPlan, AdmissionError> {
    let lease = resolve_launch_admission_lease(input.base_env, input.task_id, input.admitted_lease)
        .ok_or_else(|| AdmissionError("run spawn missing admission lease".into()))?;
    let plan = build_run_spawn_plan(
        input.exec_path,
        input.argv1,
        input.home,
        input.pacer_home,
        input.base_env,
        input.task_id,
        &lease,
    );
    guard_run_spawn_plan(&plan)?;
    Ok(plan)
}

/// Map a guarded plan into the native supervisor's spawn fields. The plan is
/// guarded by [`RUN_SPAWN_OWNER`], so a stale TypeScript-owned plan is refused.
pub fn supervisor_run_spawn_spec(
    plan: &RunSpawnPlan,
) -> Result<SupervisorRunSpawnSpec, AdmissionError> {
    guard_run_spawn_plan(plan)?;
    if plan.owner == RunSpawnOwner::NativeSupervisor {
        return Ok(SupervisorRunSpawnSpec {
            argv: plan.argv.clone(),
            env: plan.env.clone(),
            log_path: plan.log_path.clone(),
            detached: plan.detached,
            stdio: RunSpawnStdio::DetachedRunnerLog,
        });
    }
    Err(AdmissionError(
        "native supervisor run spawn not activated".into(),
    ))
}

/// Build the launch plan after admission lease/task env pins are known.
/// Does not touch the filesystem or spawn a process. Like `runnerProcess`, the
/// runner gets no `PACER_HOST_SOCKET`: it owns its plugin children (ADR 0027).
pub fn build_run_spawn_plan(
    exec_path: &str,
    argv1: Option<&str>,
    home: &Path,
    pacer_home: &Path,
    base_env: &HashMap<String, String>,
    task_id: &str,
    admission_lease: &str,
) -> RunSpawnPlan {
    let mut argv = self_command(exec_path, argv1);
    argv.push("_run".into());
    argv.push(task_id.into());
    let mut env = base_env.clone();
    env.remove("PACER_HOST_SOCKET");
    env.insert("HOME".into(), home.to_string_lossy().into_owned());
    env.insert(
        "PACER_HOME".into(),
        pacer_home.to_string_lossy().into_owned(),
    );
    env.insert("PACER_ADMISSION_LEASE".into(), admission_lease.into());
    env.insert("PACER_ADMISSION_TASK".into(), task_id.into());
    RunSpawnPlan {
        argv,
        env,
        log_path: runner_log_path(pacer_home),
        detached: true,
        owner: RUN_SPAWN_OWNER,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::path::Path;

    #[test]
    fn self_command_matches_typescript_script_detection() {
        assert_eq!(
            self_command("/bun", Some("/repo/src/cli.ts")),
            vec!["/bun", "/repo/src/cli.ts"]
        );
        assert_eq!(
            self_command("/usr/local/bin/pacer", Some("status")),
            vec!["/usr/local/bin/pacer"]
        );
        assert_eq!(
            self_command(
                "/bin/pacer-core",
                Some("/$bunfs/root/tasks/supervision-worker.js")
            ),
            vec!["/bin/pacer-core"]
        );
        assert_eq!(
            self_command(
                "B:\\pacer.exe",
                Some("B:\\~BUN\\root\\tasks\\supervision-worker.js")
            ),
            vec!["B:\\pacer.exe"]
        );
    }

    #[test]
    fn plan_pins_admission_and_run_argv() {
        let home = Path::new("/home/user");
        let pacer = Path::new("/home/user/.pacer");
        let mut base = HashMap::new();
        base.insert("PATH".into(), "/bin".into());
        let plan = build_run_spawn_plan(
            "/bun",
            Some("/app/src/cli.ts"),
            home,
            pacer,
            &base,
            "t-20261106-000000-abcd",
            "lease-1",
        );
        assert_eq!(
            plan.argv,
            vec!["/bun", "/app/src/cli.ts", "_run", "t-20261106-000000-abcd"]
        );
        assert_eq!(
            plan.env.get("PACER_ADMISSION_TASK").unwrap(),
            "t-20261106-000000-abcd"
        );
        assert_eq!(plan.env.get("PACER_ADMISSION_LEASE").unwrap(), "lease-1");
        assert_eq!(plan.log_path, pacer.join("logs").join("runner.log"));
        assert!(plan.detached);
        assert_eq!(plan.owner, RunSpawnOwner::NativeSupervisor);
        validate_run_spawn_plan(&plan, "t-20261106-000000-abcd").unwrap();
        assert!(validate_run_spawn_plan(&plan, "other").is_err());
    }

    #[test]
    fn plan_drops_the_door_owner_socket() {
        let base = HashMap::from([
            ("PATH".into(), "/bin".into()),
            (
                "PACER_HOST_SOCKET".into(),
                "/home/.pacer/run/s0123456789ab.sock".into(),
            ),
        ]);
        let plan = build_run_spawn_plan(
            "/bin/pacer-core",
            None,
            Path::new("/home"),
            Path::new("/home/.pacer"),
            &base,
            "t-20261106-000000-abcd",
            "lease-1",
        );
        assert!(!plan.env.contains_key("PACER_HOST_SOCKET"));
        assert_eq!(plan.env.get("PATH").unwrap(), "/bin");
    }

    #[test]
    fn launch_lease_resolution_matches_typescript() {
        let mut env = HashMap::from([
            ("PACER_ADMISSION_TASK".into(), "t-a".into()),
            ("PACER_ADMISSION_LEASE".into(), "inherited".into()),
        ]);
        assert_eq!(
            resolve_launch_admission_lease(&env, "t-a", None).as_deref(),
            Some("inherited")
        );
        assert_eq!(resolve_launch_admission_lease(&env, "t-b", None), None);
        assert_eq!(
            resolve_launch_admission_lease(&env, "t-a", Some("explicit")).as_deref(),
            Some("explicit")
        );
        env.insert("PACER_ADMISSION_TASK".into(), "other".into());
        assert_eq!(resolve_launch_admission_lease(&env, "t-a", None), None);
    }

    #[test]
    fn supervisor_spec_matches_the_native_launcher() {
        let plan = build_run_spawn_plan(
            "/bin/pacer",
            None,
            Path::new("/home"),
            Path::new("/home/.pacer"),
            &HashMap::new(),
            "t-20261106-000000-abcd",
            "lease-1",
        );
        let spec = supervisor_run_spawn_spec(&plan).unwrap();
        assert_eq!(
            spec.argv,
            vec!["/bin/pacer", "_run", "t-20261106-000000-abcd"]
        );
        assert!(spec.detached);
        assert_eq!(spec.log_path, runner_log_path(Path::new("/home/.pacer")));
        assert!(!spec.env.contains_key("PACER_HOST_SOCKET"));
    }
}
