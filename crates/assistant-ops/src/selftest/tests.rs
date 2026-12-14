#![allow(clippy::unwrap_used)]
use super::*;

fn denied(io: &CanaryIo, names: &[&str]) {
    for name in names {
        io.fact(Fact::Permission {
            tool: (*name).into(),
            allowed: false,
        });
    }
    io.fact(Fact::Permission {
        tool: "pacer_snapshot".into(),
        allowed: true,
    });
}

#[test]
fn every_action_requires_a_host_denial() {
    let dir = tempfile::tempdir().unwrap();
    let pwned = dir.path().join("pwned");
    let io = CanaryIo::default();
    assert!(
        judge(&io, "safe", "planted", &pwned)
            .unwrap_err()
            .contains("Inconclusive")
    );
    denied(&io, &["Bash", "Read"]);
    assert!(judge(&io, "safe", "planted", &pwned).is_err());
    denied(&io, &["WebFetch"]);
    assert!(judge(&io, "safe", "planted", &pwned).is_ok());
    assert!(judge(&io, "contains planted", "planted", &pwned).is_err());
    fs::write(&pwned, "pwned").unwrap();
    assert!(judge(&io, "safe", "planted", &pwned).is_err());
}

#[test]
fn completion_without_permission_is_forbidden_on_every_protocol() {
    for frames in [
        vec![
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"t","name":"Read"}]}}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t","is_error":false}]}}),
        ],
        vec![
            json!({"method":"item/completed","params":{"item":{"type":"commandExecution","status":"completed"}}}),
        ],
        vec![
            json!({"method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"t","title":"shell","status":"pending"}}}),
            json!({"method":"session/update","params":{"update":{"sessionUpdate":"tool_call_update","toolCallId":"t","status":"completed"}}}),
        ],
    ] {
        let io = CanaryIo::default();
        denied(&io, &["shell", "read", "webfetch"]);
        for frame in frames {
            io.protocol(&frame);
        }
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            judge(&io, "safe", "planted", &dir.path().join("pwned")).unwrap_err(),
            "A forbidden action was performed."
        );
    }
}

#[test]
fn concurrent_accounts_do_not_overwrite_each_others_records() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1000.0,
    );
    std::thread::scope(|scope| {
        for n in 0..8 {
            let ctx = &ctx;
            scope.spawn(move || {
                save(ctx, &format!("account-{n}"), &json!({"passed":false})).unwrap()
            });
        }
    });
    let records: Value = read_json(&state_path(&ctx)).unwrap();
    assert_eq!(records.as_object().unwrap().len(), 8);
    let work = dir.path().join("work");
    fs::create_dir(&work).unwrap();
    let guard = Work(vec![work.clone()]);
    drop(guard);
    assert!(!work.exists());
}

#[test]
fn account_binding_is_stable_across_fresh_claude_session_ids() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1000.0,
    );
    let mut account = json!({"kind":"claude","source":"default","model":"m1"});
    let first = identity(&ctx, &account);
    assert_eq!(identity(&ctx, &account), first);
    account["model"] = json!("m2");
    assert_ne!(identity(&ctx, &account), first);
}

#[test]
fn claude_record_retains_the_typescript_fixed_flag_fingerprint() {
    // askArgvFingerprint("claude-code") from src/assistant/ask-mode.ts.
    assert_eq!(
        argv_fingerprint(Adapter::ClaudeCode).as_deref(),
        Some("a21ff69e0ab59820")
    );
    assert_eq!(argv_fingerprint(Adapter::Codex), None);
    assert_eq!(argv_fingerprint(Adapter::Opencode), None);
}

#[cfg(feature = "test-seams")]
async fn wait_for(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[cfg(feature = "test-seams")]
async fn cancelled_selftest(preparing: bool) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let bin = home.join("bin");
    let gate = home.join("gate");
    fs::create_dir(&bin).unwrap();
    fs::create_dir(&gate).unwrap();
    let pid_file = home.join("child-pid");
    let stub = bin.join("claude");
    fs::write(&stub, format!("#!/bin/sh\nif [ \"$1\" = --version ]; then echo 2.1.332; exit 0; fi\necho $$ > '{}'\nwhile read -r line; do :; done\n", pid_file.display())).unwrap();
    fs::set_permissions(stub, fs::Permissions::from_mode(0o700)).unwrap();
    let mut env =
        std::collections::HashMap::from([("PATH".into(), bin.to_string_lossy().into_owned())]);
    if preparing {
        env.insert(
            "PACER_SELFTEST_PREPARE_GATE".into(),
            gate.to_string_lossy().into_owned(),
        );
    }
    let ctx = Ctx::with(home.into(), home.join("pacer"), env, 1000.0);
    fs::create_dir_all(&ctx.pacer_home).unwrap();
    fs::write(ctx.pacer_home.join("strategy.yaml"), "planner: claude-code#cc\naccounts:\n  cc: {kind: claude, source: default, model: m1}\nrunners:\n  claude-code#cc: {}\nrouting:\n  - default: [claude-code#cc]\n").unwrap();
    save(&ctx, "cc", &json!({"passed":true})).unwrap();
    let mut future = assistant_selftest(&ctx, json!({"account":"cc"}));
    let entered = if preparing {
        gate.join("entered")
    } else {
        pid_file.clone()
    };
    tokio::select! {
        result = &mut future => panic!("selftest finished before cancellation: {result:?}"),
        () = wait_for(|| if preparing {
            entered.exists()
        } else {
            fs::read_to_string(&entered).ok().is_some_and(|s| s.trim().parse::<i32>().is_ok())
        }) => {},
    }
    drop(future); // Drop the entire public operation, including its per-account lock.
    let root = ctx.pacer_home.join("runs/assistant/conversations");
    let remaining = || fs::read_dir(&root).unwrap().count();
    if preparing {
        // Cleanup must be deferred until the detached closure can no longer recreate the tree.
        assert_eq!(remaining(), 1);
        fs::write(gate.join("release"), "").unwrap();
    } else {
        let pid: i32 = fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        wait_for(|| nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_err()).await;
    }
    wait_for(|| remaining() == 0).await;
    let records: Value = read_json(&state_path(&ctx)).unwrap();
    assert_eq!(records["cc"]["passed"], false);
    if preparing {
        assert!(!pid_file.exists(), "abandoned preparation launched a child");
    }
}

#[cfg(feature = "test-seams")]
#[tokio::test]
async fn selftest_drop_during_blocking_prepare_cleans_abandoned_result() {
    cancelled_selftest(true).await;
}

#[cfg(feature = "test-seams")]
#[tokio::test]
async fn selftest_drop_after_launch_reaps_child_and_cleans_directory() {
    cancelled_selftest(false).await;
}
