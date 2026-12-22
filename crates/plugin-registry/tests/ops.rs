//! The plugin operations over the native runtime: list, doctor, enable, disable, remove,
//! the retired install, and a settings read, all with no TypeScript core.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::result_large_err)]
mod support;
use pacer_foundation::api::Code;
use pacer_plugin_ops::{mutations::MutationOperations, public::PublicOperations};
use pacer_plugin_registry::{Host, NativeRuntime};
use serde_json::{Value, json};
use std::{fs, time::Duration};
use support::{Fx, manifest};

async fn read(
    fx: &Fx,
    host: &std::sync::Arc<Host>,
    op: &str,
    p: Value,
) -> Result<Value, pacer_foundation::api::CoreError> {
    let mut rt = NativeRuntime::new(host.clone());
    PublicOperations::default()
        .call(&fx.ctx, &mut rt, op, p)
        .await
}

async fn mutate(
    fx: &Fx,
    ops: &MutationOperations,
    host: &std::sync::Arc<Host>,
    op: &str,
    p: Value,
) -> Result<Value, pacer_foundation::api::CoreError> {
    let mut rt = NativeRuntime::new(host.clone());
    ops.call(&fx.ctx, &mut rt, op, p).await
}

#[tokio::test]
async fn list_enable_disable_remove_with_no_core() {
    let fx = Fx::new();
    fx.install("fx-ops");
    let mut m = manifest("fx-planner");
    m["contributes"] = json!({"assistant": {}});
    fx.install_with("fx-planner", m);
    let host = fx.host();
    let ops = MutationOperations::default();

    let listed = read(&fx, &host, "plugin.list", json!({})).await.unwrap();
    let rows = listed["plugins"].as_array().unwrap();
    // The 14 bundled plugins are listed with the two folders (N6a1).
    assert_eq!(rows.len(), 16, "{listed}");
    assert_eq!(rows.iter().filter(|r| r["bundled"] == true).count(), 14);
    let row = |id: &str| rows.iter().find(|r| r["id"] == id).unwrap().clone();
    assert_eq!(row("fx-ops")["state"], "needs_grant");
    assert_eq!(row("fx-ops")["bundled"], false);
    assert_eq!(row("fx-planner")["state"], "refused");
    assert_eq!(
        row("fx-planner")["error"],
        "only bundled plugins may serve the assistant extension point until installed plugins are sandboxed"
    );
    assert!(listed.get("service").is_none());

    // Enable without the grant flag reports what it needs; nothing is written.
    let needs = mutate(&fx, &ops, &host, "plugin.enable", json!({"id": "fx-ops"}))
        .await
        .unwrap();
    assert_eq!(needs["state"], "needs_grant");
    assert_eq!(needs["needs"], json!(["log"]));
    // A refused plugin cannot be enabled.
    let err = mutate(
        &fx,
        &ops,
        &host,
        "plugin.enable",
        json!({"id": "fx-planner", "grant": true}),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, Code::PluginRefused);

    let done = mutate(
        &fx,
        &ops,
        &host,
        "plugin.enable",
        json!({"id": "fx-ops", "grant": true}),
    )
    .await
    .unwrap();
    assert_eq!(done, json!({"id": "fx-ops", "state": "idle"}));
    let strategy = fs::read_to_string(fx.ctx.pacer_home.join("strategy.yaml")).unwrap();
    assert!(
        strategy.contains("fx-ops") && strategy.contains("log"),
        "{strategy}"
    );

    // The doctor starts the child and pings it.
    let doctor = read(&fx, &host, "plugin.doctor", json!({"id": "fx-ops"}))
        .await
        .unwrap();
    let report = &doctor["reports"][0];
    assert_eq!(report["ok"], true, "{doctor}");
    assert_eq!(report["state"], "ready");
    assert!(report["pid"].is_number());

    let off = mutate(&fx, &ops, &host, "plugin.disable", json!({"id": "fx-ops"}))
        .await
        .unwrap();
    assert_eq!(off, json!({"id": "fx-ops", "state": "disabled"}));
    assert!(
        host.snapshot(&fx.ctx)
            .unwrap()
            .iter()
            .all(|e| e.pid.is_none())
    );

    let gone = mutate(&fx, &ops, &host, "plugin.remove", json!({"id": "fx-ops"}))
        .await
        .unwrap();
    assert_eq!(gone, json!({"id": "fx-ops", "removed": true}));
    assert!(!fx.dir("fx-ops").exists());
    let strategy = fs::read_to_string(fx.ctx.pacer_home.join("strategy.yaml")).unwrap();
    assert!(!strategy.contains("fx-ops"), "{strategy}");
    let err = mutate(&fx, &ops, &host, "plugin.remove", json!({"id": "fx-ops"}))
        .await
        .unwrap_err();
    assert_eq!(err.code, Code::UnknownPlugin);
    host.shutdown().await;
}

#[tokio::test]
async fn enable_clears_a_failing_plugin() {
    let fx = Fx::new();
    fx.install("fx-flaky");
    fx.grant("fx-flaky");
    let host = fx.host();
    let ops = MutationOperations::default();
    for _ in 0..3 {
        let _ = host
            .call(
                &fx.ctx,
                "fx-flaky",
                "fx.die",
                json!({}),
                Duration::from_secs(10),
            )
            .await;
    }
    let listed = read(&fx, &host, "plugin.list", json!({})).await.unwrap();
    let flaky = listed["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "fx-flaky")
        .unwrap()
        .clone();
    assert_eq!(flaky["state"], "failing");
    assert!(
        flaky["error"]
            .as_str()
            .unwrap()
            .contains("exited with code 3")
    );
    let again = mutate(&fx, &ops, &host, "plugin.enable", json!({"id": "fx-flaky"}))
        .await
        .unwrap();
    assert_eq!(again["state"], "idle");
    assert!(
        host.call(
            &fx.ctx,
            "fx-flaky",
            "fx.echo",
            json!({}),
            Duration::from_secs(10)
        )
        .await
        .is_ok()
    );
    host.shutdown().await;
}

#[tokio::test]
async fn install_is_a_retired_refusal_and_bad_ids_are_invalid() {
    let fx = Fx::new();
    let host = fx.host();
    let ops = MutationOperations::default();
    let err = mutate(&fx, &ops, &host, "plugin.install", json!({}))
        .await
        .unwrap_err();
    assert_eq!(err.code, Code::NotAllowed);
    for bad in ["../x", "a/b", "A", "x"] {
        let err = mutate(&fx, &ops, &host, "plugin.remove", json!({"id": bad}))
            .await
            .unwrap_err();
        assert_eq!(err.code, Code::InvalidInput, "{bad}");
    }
    // Remove never follows a redirected plugin folder.
    fx.install("fx-real");
    let outside = fx.tmp.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep.txt"), "x").unwrap();
    std::os::unix::fs::symlink(&outside, fx.root().join("fx-link")).unwrap();
    let err = mutate(&fx, &ops, &host, "plugin.remove", json!({"id": "fx-link"}))
        .await
        .unwrap_err();
    assert!(outside.join("keep.txt").exists(), "{err:?}");
    host.shutdown().await;
}

#[tokio::test]
async fn disk_only_list_says_the_service_is_not_running() {
    let fx = Fx::new();
    fx.install("fx-disk");
    fx.grant("fx-disk");
    let host = Host::disk_only(fx.cfg(None));
    let listed = read(&fx, &host, "plugin.list", json!({})).await.unwrap();
    assert_eq!(listed["service"], "not running");
    let disk = listed["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "fx-disk")
        .unwrap()
        .clone();
    assert_eq!(disk["pid"], Value::Null);
    assert_eq!(disk["error"], Value::Null);
    // Config edits still work with no service.
    let ops = MutationOperations::default();
    let off = mutate(&fx, &ops, &host, "plugin.disable", json!({"id": "fx-disk"}))
        .await
        .unwrap();
    assert_eq!(off["state"], "disabled");
}
