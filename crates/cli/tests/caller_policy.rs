//! The caller policy of `pacer api call` (TypeScript `assertCallerCanInvoke`).
#![allow(clippy::unwrap_used)]
use pacer_cli::{
    caller_policy::{Policy, check, executor_session},
    env::CliEnv,
};
use serde_json::{Map, Value, json};
use std::{collections::HashMap, path::PathBuf};

fn env(home: &std::path::Path, pairs: &[(&str, &str)], core: bool) -> CliEnv {
    let mut vars: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| ((*k).into(), (*v).into()))
        .collect();
    vars.insert("PACER_HOME".into(), home.to_string_lossy().into_owned());
    vars.insert("HOME".into(), home.to_string_lossy().into_owned());
    let mut env = CliEnv::from_vars(vars);
    env.core = core;
    env
}

fn params(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

fn worktree(home: &std::path::Path) -> PathBuf {
    home.join("worktrees/repo/t-20261210-120000-abcd")
}

#[test]
fn a_working_directory_in_a_task_worktree_is_an_executor_without_the_role() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let e = env(home, &[], false);
    assert!(executor_session(&e, &worktree(home)));
    assert!(executor_session(&e, &worktree(home).join("src/deep")));
    assert!(!executor_session(&e, home));
    assert!(!executor_session(
        &e,
        &home.join("worktrees/repo/not-a-task")
    ));
    let orchestrator = env(home, &[("PACER_ROLE", "orchestrator")], false);
    assert!(!executor_session(&orchestrator, &worktree(home)));
}

#[test]
fn a_task_worktree_shell_is_refused_what_only_the_person_does() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let e = env(home, &[], false);
    let cwd = worktree(home);
    for op in [
        "plugin.enable",
        "plugin.disable",
        "task.hand_back",
        "task.clean",
        "task.prune",
        "step.retry",
        "question.answer",
        "agent.connect",
        "machine.set",
        "update.apply",
        "desktop.update.apply",
        "session.agent.start",
        "assistant.ask",
        "files.search",
        "task.delegate",
        "plugin.tool.call",
        "canvas.project.open",
        "task.review",
        "run.list",
    ] {
        assert!(
            check(&e, op, &Map::new(), Some(&cwd)).is_err(),
            "{op} must be refused"
        );
    }
    for op in [
        "task.list",
        "version.get",
        "api.list",
        "desktop.update.status",
    ] {
        assert_eq!(
            check(&e, op, &Map::new(), Some(&cwd)).unwrap(),
            Policy::Allow,
            "{op}"
        );
    }
    // The same calls from outside a worktree are the person's.
    assert_eq!(
        check(&e, "plugin.enable", &Map::new(), Some(home)).unwrap(),
        Policy::Allow
    );
}

#[test]
fn an_executor_role_without_a_grant_is_refused_by_the_client_for_task_clean_and_prune() {
    // The client refuses before connecting, as the TypeScript CLI did, so the policy stays out
    // of the way; a worktree shell without the role still gets the policy text.
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let role = env(home, &[("PACER_ROLE", "executor")], false);
    let cwd = worktree(home);
    for op in ["task.clean", "task.prune"] {
        assert_eq!(
            check(&role, op, &Map::new(), Some(&cwd)).unwrap(),
            Policy::Allow,
            "{op}"
        );
        // What the caller then sees: the client's refusal, with its exact text.
        let refused = pacer_cli::client::connect(&role, op, Default::default())
            .err()
            .unwrap();
        assert_eq!(
            refused.message, "Executor client requires a scoped work grant",
            "{op}"
        );
    }
    // An assistant grant connects with its own bearer, so the client would not refuse: the
    // policy text applies.
    let assistant = env(
        home,
        &[
            ("PACER_ROLE", "executor"),
            ("PACER_ASSISTANT_GRANT", "pag_x"),
        ],
        false,
    );
    for op in ["task.clean", "task.prune"] {
        assert!(
            check(&assistant, op, &Map::new(), Some(&cwd)).is_err(),
            "{op}"
        );
    }
    let granted = env(
        home,
        &[("PACER_ROLE", "executor"), ("PACER_WORK_GRANT", "pwg_x")],
        false,
    );
    assert!(check(&granted, "task.prune", &Map::new(), Some(&cwd)).is_err());
}

#[test]
fn a_work_grant_lets_an_executor_call_plugins_and_review_children() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let e = env(home, &[("PACER_WORK_GRANT", "pwg_x")], false);
    let cwd = worktree(home);
    for op in [
        "plugin.tool.call",
        "plugin.command.run",
        "canvas.board.list",
    ] {
        assert_eq!(
            check(&e, op, &Map::new(), Some(&cwd)).unwrap(),
            Policy::Allow,
            "{op}"
        );
    }
    assert_eq!(
        check(&e, "task.review", &params(json!({"id": "t-1"})), Some(&cwd)).unwrap(),
        Policy::Allow
    );
    // send_back and retry stay with the planner, grant or not.
    assert!(
        check(
            &e,
            "task.review",
            &params(json!({"verdict": "retry"})),
            Some(&cwd)
        )
        .is_err()
    );
    assert!(check(&e, "plugin.enable", &Map::new(), Some(&cwd)).is_err());
}

#[test]
fn an_orchestrator_or_run_grant_reaches_only_the_run_grant_operations() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    for pairs in [
        vec![("PACER_RUN_GRANT", "prg_x")],
        vec![("PACER_ROLE", "orchestrator")],
    ] {
        let e = env(home, &pairs, false);
        for op in ["task.review", "step.result", "run.decide", "question.ask"] {
            assert_eq!(
                check(&e, op, &Map::new(), Some(home)).unwrap(),
                Policy::Allow,
                "{op}"
            );
        }
        for op in ["task.list", "plugin.enable", "run.answer", "task.delegate"] {
            assert!(check(&e, op, &Map::new(), Some(home)).is_err(), "{op}");
        }
    }
    // Run reads: a run grant may read; a role without the grant is a participant question.
    let grant = env(home, &[("PACER_RUN_GRANT", "prg_x")], false);
    assert_eq!(
        check(&grant, "run.list", &Map::new(), Some(home)).unwrap(),
        Policy::Allow
    );
    let role = env(home, &[("PACER_ROLE", "orchestrator")], false);
    assert!(check(&role, "run.list", &Map::new(), Some(home)).is_err());
    let role_core = env(home, &[("PACER_ROLE", "orchestrator")], true);
    assert_eq!(
        check(&role_core, "run.list", &Map::new(), Some(home)).unwrap(),
        Policy::Core
    );
}

#[test]
fn an_executor_run_read_is_the_cores_to_decide_when_the_core_is_on() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let cwd = worktree(home);
    let on = env(home, &[], true);
    assert_eq!(
        check(&on, "run.get", &Map::new(), Some(&cwd)).unwrap(),
        Policy::Core
    );
    assert!(check(&on, "run.cleanup", &Map::new(), Some(&cwd)).is_err());
    let off = env(home, &[], false);
    assert!(check(&off, "run.get", &Map::new(), Some(&cwd)).is_err());
}

#[test]
fn an_unreadable_working_directory_is_refused_unless_the_role_already_says_executor() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let person = env(home, &[], false);
    let refused = check(&person, "plugin.enable", &Map::new(), None).unwrap_err();
    assert_eq!(refused.message, "Service request failed");
    // The role settles it without the directory: the person-only refusal is the answer.
    let executor = env(home, &[("PACER_ROLE", "executor")], false);
    let refused = check(&executor, "plugin.enable", &Map::new(), None).unwrap_err();
    assert!(
        refused.message.contains("enabling a plugin"),
        "{}",
        refused.message
    );
    // An orchestrator never reads the directory.
    let orchestrator = env(home, &[("PACER_RUN_GRANT", "prg_x")], false);
    assert_eq!(
        check(&orchestrator, "task.review", &Map::new(), None).unwrap(),
        Policy::Allow
    );
}

#[test]
fn local_human_requires_a_terminal_and_excludes_each_automated_identity() {
    use pacer_cli::caller_policy::local_human;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    assert!(local_human(&env(home, &[], false), home, true));
    assert!(!local_human(&env(home, &[], false), home, false));
    assert!(!local_human(&env(home, &[], false), &worktree(home), true));
    for pair in [
        ("CODEX_THREAD_ID", "thread"),
        ("CODEX_SANDBOX", "1"),
        ("CLAUDECODE", "1"),
        ("CURSOR_AGENT", "1"),
        ("OPENCODE", "1"),
        ("AI_AGENT", "1"),
        ("PACER_PLANNER_SESSION", "codex:thread"),
        ("PACER_ROLE", "executor"),
        ("PACER_ROLE", "orchestrator"),
        ("PACER_WORK_GRANT", "pwg_x"),
        ("PACER_RUN_GRANT", "prg_x"),
    ] {
        assert!(
            !local_human(&env(home, &[pair], false), home, true),
            "{pair:?}"
        );
    }
    // Mere tool configuration and non-session marker values do not identify a planner.
    assert!(local_human(
        &env(
            home,
            &[("CODEX_HOME", "/tmp/config"), ("CLAUDECODE", "0")],
            false
        ),
        home,
        true
    ));
}

#[test]
fn paid_overflow_api_policy_blocks_enabling_but_allows_disabling_from_a_task_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let caller = env(home, &[], false);
    let enabling = params(json!({"name":"claude","allow_paid":true}));
    assert!(check(&caller, "account.set", &enabling, Some(&worktree(home))).is_err());
    assert_eq!(
        check(&caller, "account.set", &enabling, Some(home)).unwrap(),
        Policy::Allow
    );
    let disabling = params(json!({"name":"claude","allow_paid":false}));
    assert_eq!(
        check(&caller, "account.set", &disabling, Some(&worktree(home))).unwrap(),
        Policy::Allow
    );
}
