#![allow(clippy::unwrap_used, clippy::result_large_err)]
use std::collections::HashMap;

use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use serde_json::json;

use super::{PendingEdit, config_set};

fn ctx(env: &[(&str, &str)]) -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join(".pacer");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("strategy.yaml"),
        "planner: claude-code\naccounts: {claude-code: {kind: claude}, codex: {kind: codex}}\n",
    )
    .unwrap();
    let env: HashMap<String, String> = env
        .iter()
        .map(|(k, v)| ((*k).into(), (*v).into()))
        .collect();
    let ctx = Ctx::with(dir.path().into(), home, env, 1_700_000_000.0);
    (dir, ctx)
}

fn with_installer<R>(install: super::PlannerInstall, work: impl FnOnce() -> R) -> R {
    super::planner_install::PLANNER_INSTALL.sync_scope(install, work)
}

#[test]
fn a_changed_planner_runs_the_installer_and_a_failure_restores_the_strategy() {
    let (_dir, plain) = ctx(&[]);
    let path = plain.pacer_home.join("strategy.yaml");
    let before = std::fs::read_to_string(&path).unwrap();
    let params = json!({"key": "planner", "value": "codex", "integrations": "install"});
    // No installer: refused, strategy restored.
    let error = config_set(&plain, &params).unwrap_err();
    assert_eq!(error.code, Code::Unavailable);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    let failing: super::PlannerInstall = |_, old, new| {
        assert_eq!(
            (old["agent"].as_str(), new["agent"].as_str()),
            (Some("claude-code"), Some("codex"))
        );
        Err(CoreError::new(Code::Internal, "install failed"))
    };
    let error = with_installer(failing, || config_set(&plain, &params)).unwrap_err();
    assert_eq!(error.message, "install failed");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    let ok: super::PlannerInstall = |_, _, _| Ok(());
    let result = with_installer(ok, || config_set(&plain, &params)).unwrap();
    assert_eq!(result["value"], "codex");
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("planner: codex")
    );
    // An unchanged planner and `skip` never reach the installer.
    for same in [
        json!({"key": "planner", "value": "codex", "integrations": "install"}),
        json!({"key": "planner", "value": "claude-code", "integrations": "skip"}),
        json!({"key": "execution.backend", "value": "orca"}),
    ] {
        assert!(
            with_installer(failing, || config_set(&plain, &same)).is_ok(),
            "{same}"
        );
    }
}

#[test]
fn pending_edit_key_is_released_on_drop_and_unwind() {
    let key = "test:pending-edit".to_string();
    let first = PendingEdit::claim(key.clone()).unwrap();
    assert!(PendingEdit::claim(key.clone()).is_none());
    drop(first);
    let unwound = std::panic::catch_unwind(|| {
        let _held = PendingEdit::claim("test:pending-edit".into()).unwrap();
        panic!("handler failed");
    });
    assert!(unwound.is_err());
    assert!(PendingEdit::claim(key).is_some());
}

#[test]
fn held_key_refuses_a_second_edit_of_the_same_setting() {
    let (_dir, plain) = ctx(&[]);
    let path = plain.pacer_home.join("strategy.yaml");
    let _held = PendingEdit::claim(format!("{}:pacing.policy", path.display())).unwrap();
    let params = json!({"key": "pacing.policy", "value": "even"});
    let error = config_set(&plain, &params).unwrap_err();
    assert_eq!(error.code, Code::Conflict);
    assert_eq!(error.message, "This setting is already being changed");
    assert_eq!(error.hint.as_deref(), Some("Refresh and retry."));
    let other = json!({"key": "pacing.order", "value": ["codex"]});
    assert!(config_set(&plain, &other).is_ok());
}

#[test]
fn orca_backend_with_the_core_off_warns_that_orca_runners_are_excluded() {
    let (_dir, plain) = ctx(&[]);
    pacer_foundation::core_off::set_off(true);
    let result = config_set(
        &plain,
        &json!({"key": "execution.backend", "value": "orca"}),
    );
    pacer_foundation::core_off::set_off(false);
    let result = result.unwrap();
    assert_eq!(result["value"], "orca");
    let warning = result["warning"].as_str().unwrap();
    assert!(warning.contains("orca backend not available in this build"));
    assert!(!warning.contains("run directly"));
    assert!(result.get("warnings").is_none());
    let direct = config_set(
        &plain,
        &json!({"key": "execution.backend", "value": "direct"}),
    )
    .unwrap();
    assert!(direct.get("warning").is_none());
}
