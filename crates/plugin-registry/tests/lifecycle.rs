//! Lifecycle: handshake, states, sealed environment, crash window and backoff, deadlines,
//! the 1 MiB log, stop and shutdown (S2.11 scenarios 1 to 3, 5 and 7).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::result_large_err)]
mod support;
use pacer_plugin_registry::{CallError, Host};
use serde_json::json;
use std::{fs, os::unix::fs::PermissionsExt, path::Path, sync::Arc, time::Duration};
use support::Fx;

const T: Duration = Duration::from_secs(10);

async fn call(
    fx: &Fx,
    host: &Host,
    id: &str,
    method: &str,
) -> Result<serde_json::Value, CallError> {
    host.call(&fx.ctx, id, method, json!({}), T).await
}

async fn wait_for(path: &Path) -> bool {
    for _ in 0..100 {
        if path.exists() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

fn pid_alive(pid: u32) -> bool {
    pacer_exec::procs::lookup(i32::try_from(pid).unwrap()).is_some_and(|p| !p.is_dead())
}

#[tokio::test]
async fn enabled_plugin_is_idle_then_ready_after_a_call_with_a_sealed_env() {
    let fx = Fx::new();
    fx.install("fx-one");
    let host = fx.host();
    assert_eq!(fx.state(&host, "fx-one"), "needs_grant");
    fx.grant("fx-one");
    assert_eq!(fx.state(&host, "fx-one"), "idle");
    let reply = call(&fx, &host, "fx-one", "fx.echo").await.unwrap();
    assert_eq!(reply, json!({"ok": true}));
    assert_eq!(fx.state(&host, "fx-one"), "ready");
    let entry = host.snapshot(&fx.ctx).unwrap().remove(0);
    assert!(entry.pid.is_some() && entry.served == ["diagnostic"]);
    assert_eq!(
        entry.protocol.as_deref(),
        Some(pacer_plugin_protocol::VERSION)
    );
    // The child's environment: exactly these names.
    let env = fs::read_to_string(fx.dir("fx-one").join("env.txt")).unwrap();
    let mut names: Vec<&str> = env.lines().filter_map(|l| l.split('=').next()).collect();
    names.sort_unstable();
    // `/bin/sh` itself adds PWD, SHLVL and `_`; nothing pacer-shaped beyond the five.
    let pacer: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| n.starts_with("PACER_"))
        .collect();
    assert_eq!(
        pacer,
        ["PACER_HOME", "PACER_PLUGIN_ID", "PACER_PLUGIN_PROTOCOL"],
        "{env}"
    );
    for allowed in ["PATH", "HOME", "PWD", "SHLVL", "_", "OLDPWD"] {
        names.retain(|n| *n != allowed);
    }
    assert_eq!(
        names,
        ["PACER_HOME", "PACER_PLUGIN_ID", "PACER_PLUGIN_PROTOCOL"],
        "{env}"
    );
    assert!(env.contains(&format!("PACER_PLUGIN_ID={}", "fx-one")));
    host.shutdown().await;
}

#[tokio::test]
async fn disabled_ungranted_unknown_and_refused_plugins_are_not_run() {
    let fx = Fx::new();
    fx.install("fx-two");
    let host = fx.host();
    let err = call(&fx, &host, "fx-two", "fx.echo").await.unwrap_err();
    assert!(
        matches!(&err, CallError::Unavailable(m) if m.contains("needs a grant")),
        "{err}"
    );
    fx.grant("fx-two");
    pacer_plugin_ops::config::edit_config(&fx.ctx, "fx-two", Some(true), None).unwrap();
    assert_eq!(fx.state(&host, "fx-two"), "disabled");
    let err = call(&fx, &host, "fx-two", "fx.echo").await.unwrap_err();
    assert!(
        matches!(&err, CallError::Unavailable(m) if m.contains("disabled")),
        "{err}"
    );
    assert!(matches!(
        call(&fx, &host, "nope-x", "fx.echo").await,
        Err(CallError::Unknown(_))
    ));
    assert!(matches!(
        call(&fx, &host, "../fx-two", "fx.echo").await,
        Err(CallError::Unknown(_))
    ));
    // No child was started for any of them.
    assert!(!fx.dir("fx-two").join("env.txt").exists());
    host.shutdown().await;
}

#[tokio::test]
async fn a_handshake_with_another_id_or_major_is_refused_and_not_left_running() {
    for (mode, expect) in [
        ("wrongid", "does not match the manifest"),
        ("major", "protocol 2.0.0"),
    ] {
        let fx = Fx::new();
        fx.install("fx-hello");
        fx.set_mode("fx-hello", mode);
        fx.grant("fx-hello");
        let host = fx.host();
        let err = call(&fx, &host, "fx-hello", "fx.echo").await.unwrap_err();
        assert!(
            matches!(&err, CallError::Refused(m) if m.contains(expect)),
            "{mode}: {err}"
        );
        let entry = host.snapshot(&fx.ctx).unwrap().remove(0);
        assert!(entry.pid.is_none(), "{mode}: child left running");
        assert_eq!(entry.state, "failing", "{mode}");
        assert!(entry.error.unwrap().contains("handshake refused"));
        // Enabling clears it and the next call starts and refuses afresh.
        host.reset("fx-hello");
        assert_eq!(fx.state(&host, "fx-hello"), "idle");
        host.shutdown().await;
    }
}

#[tokio::test]
async fn three_crashes_in_a_minute_mean_failing_until_enabled() {
    let fx = Fx::new();
    fx.install("fx-die");
    fx.grant("fx-die");
    let host = fx.host();
    for n in 1..=3 {
        let err = call(&fx, &host, "fx-die", "fx.die").await.unwrap_err();
        assert!(
            matches!(&err, CallError::Unavailable(m) if m.contains("plugin fx-die exited with code 3")),
            "crash {n}: {err}"
        );
    }
    assert_eq!(fx.state(&host, "fx-die"), "failing");
    let err = call(&fx, &host, "fx-die", "fx.echo").await.unwrap_err();
    assert!(
        matches!(&err, CallError::Unavailable(m) if m.contains("is failing") && m.contains("exited with code 3") && m.contains("plugin.enable")),
        "{err}"
    );
    assert_eq!(host.snapshot(&fx.ctx).unwrap()[0].restarts, 3);
    // Enabling clears the window; the plugin can start again.
    host.reset("fx-die");
    assert_eq!(fx.state(&host, "fx-die"), "idle");
    assert_eq!(
        call(&fx, &host, "fx-die", "fx.echo").await.unwrap(),
        json!({"ok": true})
    );
    host.shutdown().await;
}

#[tokio::test]
async fn a_call_past_its_deadline_cancels_the_plugin_and_times_out() {
    let fx = Fx::new();
    fx.install("fx-slow");
    fx.grant("fx-slow");
    let host = fx.host();
    let started = std::time::Instant::now();
    let err = host
        .call(
            &fx.ctx,
            "fx-slow",
            "fx.slow",
            json!({}),
            Duration::from_millis(1500),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CallError::Timeout(_)), "{err}");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(
        wait_for(&fx.dir("fx-slow").join("cancel.txt")).await,
        "no $/cancel reached the plugin"
    );
    // A timeout is not a crash: the plugin stays ready and answers the next call.
    assert_eq!(fx.state(&host, "fx-slow"), "ready");
    assert_eq!(
        call(&fx, &host, "fx-slow", "fx.echo").await.unwrap(),
        json!({"ok": true})
    );
    host.shutdown().await;
}

#[tokio::test]
async fn stderr_is_capped_at_one_mebibyte_and_the_log_is_private() {
    let fx = Fx::new();
    fx.install("fx-noisy");
    fx.grant("fx-noisy");
    let host = fx.host();
    call(&fx, &host, "fx-noisy", "fx.stderr").await.unwrap();
    // The flood follows the reply: wait until the log stops growing.
    let log = fx.ctx.pacer_home.join("logs/plugins/fx-noisy.log");
    let (mut last, mut size) = (0, 0);
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        size = fs::metadata(&log).map_or(0, |m| m.len());
        if size > 0 && size == last {
            break;
        }
        last = size;
    }
    assert!(size <= 1024 * 1024 + 8192, "log is {size} bytes");
    assert_eq!(
        fs::metadata(&log).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(log.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    host.shutdown().await;
}

#[tokio::test]
async fn capability_requests_are_denied_until_a_broker_exists() {
    let fx = Fx::new();
    fx.install("fx-cap");
    fx.grant("fx-cap");
    let host = fx.host();
    call(&fx, &host, "fx-cap", "fx.cap").await.unwrap();
    let answer = fs::read_to_string(fx.dir("fx-cap").join("cap.txt")).unwrap();
    assert!(answer.contains("capability_denied"), "{answer}");
    assert!(!answer.contains("root:"), "{answer}");
    host.shutdown().await;
}

#[tokio::test]
async fn stop_and_shutdown_end_the_children() {
    let fx = Fx::new();
    for id in ["fx-a1", "fx-b1"] {
        fx.install(id);
        fx.grant(id);
    }
    let host = fx.host();
    call(&fx, &host, "fx-a1", "fx.echo").await.unwrap();
    call(&fx, &host, "fx-b1", "fx.echo").await.unwrap();
    let entries = host.snapshot(&fx.ctx).unwrap();
    let pid = |id: &str| entries.iter().find(|e| e.id == id).unwrap().pid.unwrap();
    let (a, b) = (pid("fx-a1"), pid("fx-b1"));
    host.stop("fx-a1").await.unwrap();
    assert!(!pid_alive(a) && pid_alive(b));
    // A stop is not a crash.
    assert_eq!(fx.state(&host, "fx-a1"), "idle");
    assert_eq!(host.snapshot(&fx.ctx).unwrap()[0].restarts, 0);
    host.shutdown().await;
    assert!(!pid_alive(b));
    // Nothing starts after shutdown.
    assert!(call(&fx, &host, "fx-a1", "fx.echo").await.is_err());
}

#[tokio::test]
async fn disabling_in_config_stops_a_running_child_at_the_next_snapshot() {
    let fx = Fx::new();
    fx.install("fx-off");
    fx.grant("fx-off");
    let host = fx.host();
    call(&fx, &host, "fx-off", "fx.echo").await.unwrap();
    let pid = host.snapshot(&fx.ctx).unwrap()[0].pid.unwrap();
    pacer_plugin_ops::config::edit_config(&fx.ctx, "fx-off", Some(true), None).unwrap();
    let entry = host.snapshot(&fx.ctx).unwrap().remove(0);
    assert_eq!(entry.state, "disabled");
    for _ in 0..40 {
        if !pid_alive(pid) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!pid_alive(pid));
    host.shutdown().await;
}

#[tokio::test]
async fn disk_only_lists_without_running_anything() {
    let fx = Fx::new();
    fx.install("fx-disk");
    fx.grant("fx-disk");
    let host = Host::disk_only(fx.cfg(None));
    let entries = host.snapshot(&fx.ctx).unwrap();
    assert_eq!(entries[0].state, "idle");
    assert!(entries[0].pid.is_none() && entries[0].error.is_none());
    let err = call(&fx, &host, "fx-disk", "fx.echo").await.unwrap_err();
    assert!(
        matches!(&err, CallError::Unavailable(m) if m.contains("service is not running")),
        "{err}"
    );
    assert!(!fx.dir("fx-disk").join("env.txt").exists());
}

/// A stand-in for `pacer _attempt-exec - <cwd> <entry>`: consumes the one-byte release,
/// then runs the entry, so the entry sees a clean stdin.
fn fake_gate(fx: &Fx) -> std::path::PathBuf {
    let path = fx.tmp.path().join("fake-pacer");
    fs::write(
        &path,
        "#!/bin/sh\n[ \"$1\" = _attempt-exec ] || exit 2\ndd bs=1 count=1 of=/dev/null 2>/dev/null || exit 0\ncd \"$3\" && exec \"$4\"\n",
    )
    .unwrap();
    // Arguments: _attempt-exec - <cwd> <entry>
    fs::write(
        &path,
        "#!/bin/sh\n[ \"$1\" = _attempt-exec ] || exit 2\nn=$(dd bs=1 count=1 2>/dev/null | wc -c)\n[ \"$n\" -eq 1 ] || exit 0\ncd \"$3\" && exec \"$4\"\n",
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[tokio::test]
async fn the_entry_starts_only_after_the_gate_is_released() {
    let fx = Fx::new();
    fx.install("fx-gate");
    fx.grant("fx-gate");
    let host = Host::serving(fx.cfg(Some(fake_gate(&fx))));
    assert_eq!(
        call(&fx, &host, "fx-gate", "fx.echo").await.unwrap(),
        json!({"ok": true})
    );
    host.shutdown().await;
    assert!(Arc::strong_count(&host) >= 1);
}
