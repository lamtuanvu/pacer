#![allow(clippy::unwrap_used)]
use std::collections::HashMap;

use pacer_foundation::{Ctx, api::Code};
use serde_json::json;

use super::{PendingEdit, config_set, planner_install_exception};

fn ctx(env: &[(&str, &str)]) -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join(".pacer");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("strategy.yaml"),
        "planner: claude-code\nproviders: {claude-code: {}, codex: {}}\n",
    )
    .unwrap();
    let env: HashMap<String, String> = env
        .iter()
        .map(|(k, v)| ((*k).into(), (*v).into()))
        .collect();
    let ctx = Ctx::with(dir.path().into(), home, env, 1_700_000_000.0);
    (dir, ctx)
}

#[test]
fn only_changed_planner_installs_take_the_named_exception() {
    let (_dir, plain) = ctx(&[]);
    let excepted = |ctx: &Ctx, params| planner_install_exception(ctx, &params);
    assert!(excepted(
        &plain,
        json!({"key": "planner", "value": "codex", "integrations": "install"})
    ));
    // Orca readiness is now answered natively, not forwarded.
    assert!(!excepted(
        &plain,
        json!({"key": "execution.backend", "value": "orca"})
    ));
    for native in [
        json!({"key": "planner", "value": "claude-code", "integrations": "install"}),
        json!({"key": "planner", "value": "codex", "integrations": "skip"}),
        json!({"key": "planner", "value": "codex"}),
        json!({"key": "planner", "value": "nobody", "integrations": "install"}),
        json!({"key": "planner", "value": "Not A Runner", "integrations": "install"}),
        json!({"key": "execution.backend", "value": "direct"}),
        json!({"key": "execution.backend", "value": "elsewhere"}),
        json!({"key": "pacing.policy", "value": "even"}),
        json!({"key": "nope", "value": 1}),
    ] {
        assert!(!excepted(&plain, native.clone()), "{native}");
    }
    let (_dir, env) = ctx(&[("PACER_BACKEND", "orca")]);
    assert!(!excepted(
        &env,
        json!({"key": "execution.backend", "value": "orca"})
    ));
    let (_dir, executor) = ctx(&[("PACER_ROLE", "executor")]);
    assert!(!excepted(
        &executor,
        json!({"key": "planner", "value": "codex", "integrations": "install"})
    ));
}

#[tokio::test]
async fn planner_changed_after_the_exception_check_replies_like_a_strategy_changed_during_edit() {
    let (_dir, plain) = ctx(&[]);
    let params = json!({"key": "planner", "value": "claude-code", "integrations": "install"});
    assert!(!planner_install_exception(&plain, &params));
    let path = plain.pacer_home.join("strategy.yaml");
    let raced = "planner: codex\nproviders: {claude-code: {}, codex: {}}\n";
    std::fs::write(&path, raced).unwrap();
    let error = config_set(&plain, &params).await.unwrap_err();
    assert_eq!(error.code, Code::Conflict);
    assert_eq!(error.message, "Strategy changed during edit");
    assert_eq!(error.hint.as_deref(), Some("Refresh and retry."));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), raced);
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

#[tokio::test]
async fn held_key_refuses_a_second_edit_of_the_same_setting() {
    let (_dir, plain) = ctx(&[]);
    let path = plain.pacer_home.join("strategy.yaml");
    let _held = PendingEdit::claim(format!("{}:pacing.policy", path.display())).unwrap();
    let params = json!({"key": "pacing.policy", "value": "even"});
    let error = config_set(&plain, &params).await.unwrap_err();
    assert_eq!(error.code, Code::Conflict);
    assert_eq!(error.message, "This setting is already being changed");
    assert_eq!(error.hint.as_deref(), Some("Refresh and retry."));
    let other = json!({"key": "pacing.order", "value": ["codex"]});
    assert!(config_set(&plain, &other).await.is_ok());
}

fn ctx_with_orca(script: &str) -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join(".pacer");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("strategy.yaml"),
        "planner: claude-code\nproviders: {claude-code: {}, codex: {}}\n",
    )
    .unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let exe = bin.join("orca");
    std::fs::write(&exe, format!("#!/bin/sh\n{script}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let env = HashMap::from([
        ("PATH".into(), bin.to_string_lossy().into_owned()),
        ("HOME".into(), dir.path().to_string_lossy().into_owned()),
    ]);
    let ctx = Ctx::with(dir.path().into(), home, env, 1_700_000_000.0);
    (dir, ctx)
}

#[tokio::test]
async fn orca_backend_without_pacer_backend_warns_when_orca_is_not_ready() {
    let (_dir, ctx) = ctx_with_orca("exit 1");
    let result = config_set(&ctx, &json!({"key":"execution.backend","value":"orca"}))
        .await
        .unwrap();
    assert_eq!(result["value"], "orca");
    assert_eq!(
        result["warning"],
        "Orca isn't running; tasks run directly until it is."
    );
    assert!(result.get("notes").is_none());
}

#[tokio::test]
async fn orca_backend_probe_short_circuits_when_orca_reports_ready() {
    let (_dir, ctx) = ctx_with_orca(
        "printf '%s\\n' '{\"ok\":true,\"result\":{\"runtime\":{\"state\":\"ready\",\"reachable\":true}}}'",
    );
    let result = config_set(&ctx, &json!({"key":"execution.backend","value":"orca"}))
        .await
        .unwrap();
    assert_eq!(result["value"], "orca");
    assert!(result.get("warning").is_none());
}

#[tokio::test]
async fn orca_readiness_never_holds_the_edit_key_and_stops_at_three_seconds() {
    let (_dir, ctx) = ctx_with_orca("sleep 30");
    let started = std::time::Instant::now();
    let result = config_set(&ctx, &json!({"key":"execution.backend","value":"orca"}))
        .await
        .unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(
        result["warning"],
        "Orca isn't running; tasks run directly until it is."
    );
    // The guard is released before the probe: a second edit can claim the key.
    let path = ctx.pacer_home.join("strategy.yaml");
    assert!(super::PendingEdit::claim(format!("{}:pacing.policy", path.display())).is_some());
}
