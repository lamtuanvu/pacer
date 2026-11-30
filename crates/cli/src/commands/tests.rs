//! Caller-identity parity tests for the client-side `assertCallerCanInvoke` port.

use super::*;
use std::{collections::HashMap, path::Path};

fn env(entries: &[(&str, &str)]) -> Env {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect::<HashMap<_, _>>()
}

#[test]
fn task_ids_have_the_shipped_shape() {
    assert!(is_task_id("t-20261130-193258-babc"));
    assert!(!is_task_id("t-20261130-193258-bab"));
    assert!(!is_task_id("t-2026113-193258-babc"));
    assert!(!is_task_id("t-20261130-19325-babc"));
    assert!(!is_task_id("t-20261130-193258-babg"));
}

#[test]
fn task_worktrees_and_orca_worktrees_are_executor_sessions() {
    let env = env(&[("PACER_HOME", "/sandbox/home")]);
    assert!(executor_session_in(
        &env,
        Path::new("/sandbox/home/worktrees/repo/t-20261130-193258-babc")
    ));
    assert!(executor_session_in(
        &env,
        Path::new("/x/orca/workspaces/ws/pacer-t-20261130-193258-babc-codex/src")
    ));
    assert!(!executor_session_in(
        &env,
        Path::new("/sandbox/home/worktrees/repo/not-a-task")
    ));
    assert!(!executor_session_in(&env, Path::new("/sandbox/repo")));
}

#[test]
fn role_environment_wins_over_paths() {
    let executor = env(&[("PACER_ROLE", "executor")]);
    assert!(executor_session_in(&executor, Path::new("/elsewhere")));
    let orchestrator = env(&[("PACER_ROLE", "orchestrator")]);
    assert!(!executor_session_in(
        &orchestrator,
        Path::new("/x/orca/workspaces/ws/pacer-t-20261130-193258-babc-codex")
    ));
}

#[test]
fn caller_refusals_match_the_ts_text() {
    let executor = env(&[("PACER_ROLE", "executor")]);
    assert_eq!(
        caller_refusal(&executor, "machine.rotate"),
        Some(
            "PACER_ROLE=executor: renaming or rotating this machine is for the operator, not executor sessions."
        )
    );
    assert_eq!(
        caller_refusal(&executor, "discovery.network.set"),
        Some(
            "PACER_ROLE=executor: pairing and LAN discovery settings are for the operator, not executor sessions."
        )
    );
    assert_eq!(
        caller_refusal(&executor, "session.create"),
        Some(
            "PACER_ROLE=executor: pacer executors cannot delegate onward; complete the assigned task directly."
        )
    );
    assert_eq!(
        caller_refusal(&executor, "desktop.update.check"),
        Some("PACER_ROLE=executor: upgrades are not allowed from a delegated task.")
    );
    assert_eq!(caller_refusal(&executor, "desktop.update.status"), None);
    let orchestrator = env(&[("PACER_ROLE", "orchestrator")]);
    assert_eq!(
        caller_refusal(&orchestrator, "machine.set"),
        Some("PACER_ROLE=orchestrator: only run-grant operations are allowed on this turn.")
    );
    let empty_grant = env(&[("PACER_RUN_GRANT", "")]);
    assert_eq!(caller_refusal(&empty_grant, "session.resume"), None);
}
