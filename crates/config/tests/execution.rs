#![allow(clippy::unwrap_used)]
use pacer_config::{
    Strategy,
    execution::{Backend, LaunchMode, MemoryPressureLimit},
    strategy::StrategyError,
};
use std::path::Path;

const BASE: &str = "planner: claude-code\naccounts:\n  claude-code: {kind: claude}\n";

fn load(execution: &str) -> Result<Strategy, StrategyError> {
    Strategy::parse(
        &format!("{BASE}execution:\n{execution}"),
        Path::new("s.yaml"),
        "default",
    )
}

fn problems(execution: &str) -> Vec<String> {
    match load(execution) {
        Err(StrategyError::Invalid { problems, .. }) => problems,
        other => panic!("expected problems, got {other:?}"),
    }
}

#[test]
fn defaults_apply_when_the_section_is_absent_or_empty() {
    let s = Strategy::parse(BASE, Path::new("s.yaml"), "default").unwrap();
    let e = &s.execution;
    assert!(e.auto_clean);
    assert_eq!(e.local_max_tasks, Some(3));
    assert!(e.build_cache);
    assert_eq!((e.run_log_days, e.run_log_max), (7, 200));
    assert_eq!(e.local_memory_pressure_limit, MemoryPressureLimit::Critical);
    assert_eq!(e.local_load_limit, None);
    assert_eq!(e.launch_mode, LaunchMode::Interactive);
    assert_eq!(e.backend, Backend::Auto);
    assert_eq!(
        (e.idle_after_s, e.idle_fail_s, e.transient_retry_s),
        (600, 1800, 600)
    );
    assert_eq!(e.no_progress_s, 1800);
}

#[test]
fn every_key_is_validated_at_load() {
    for (yaml, needle) in [
        ("  auto_clean: 1\n", "auto_clean must be a boolean"),
        (
            "  local_max_tasks: 0\n",
            "local_max_tasks must be a whole number",
        ),
        (
            "  local_memory_pressure_limit: x\n",
            "critical, warning or off",
        ),
        ("  local_load_limit: -1\n", "positive number"),
        ("  launch_mode: x\n", "interactive or headless"),
        ("  exec_backend: x\n", "unknown key \"exec_backend\""),
        ("  backend: x\n", "must be one of auto, orca, direct"),
        ("  worktree: x\n", "execution.worktree must be one of"),
        ("  base_branch: -x\n", "base_branch must be a branch"),
        ("  registerRepos: 1\n", "registerRepos must be a boolean"),
        ("  idle_after_min: 0\n", "between 1 and 1440"),
        ("  idle_after_min: 40\n", "idle_fail_min must be greater"),
        ("  no_progress_min: 5\n", "no_progress_min must be greater"),
        ("  session: x\n", "pipe or pty"),
        ("  session_log_mb: 300\n", "between 1 and 256"),
        ("  session_retention_days: 0\n", "between 1 and 3650"),
    ] {
        let found = problems(yaml);
        assert!(
            found.iter().any(|p| p.contains(needle)),
            "{yaml}: {found:?}"
        );
    }
}

#[test]
fn valid_values_read_into_the_typed_section() {
    let s = load("  backend: orca\n  local_max_tasks: 3\n  local_load_limit: 1.5\n  launch_mode: headless\n  idle_after_min: 5\n  no_progress_min: 20\n  session: pty\n").unwrap();
    let e = s.execution;
    assert_eq!(e.backend, Backend::Orca);
    assert_eq!(e.local_max_tasks, Some(3));
    assert_eq!(e.local_load_limit, Some(1.5));
    assert_eq!(e.launch_mode, LaunchMode::Headless);
    assert_eq!((e.idle_after_s, e.no_progress_s), (300, 1200));
    assert_eq!(e.session_pty, Some(true));
}

#[test]
fn disk_release_keys_validate_like_typescript() {
    assert!(load("  build_cache: false\n  run_log_days: 0\n  run_log_max: 200\n").is_ok());
    assert!(
        problems("  build_cache: yes\n")
            .iter()
            .any(|p| p == "execution.build_cache must be a boolean")
    );
    for (key, bad, max) in [
        ("run_log_days", "-1", "3650"),
        ("run_log_days", "3651", "3650"),
        ("run_log_max", "1.5", "100000"),
    ] {
        let want = format!("execution.{key} must be an integer between 0 and {max}");
        assert!(
            problems(&format!("  {key}: {bad}\n")).contains(&want),
            "{key}={bad}"
        );
    }
}
