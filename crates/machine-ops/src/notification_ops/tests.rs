#![allow(clippy::unwrap_used)]
use super::*;
use crate::client_ops;
use std::collections::HashMap;

fn ctx(now: f64) -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    (dir, Ctx::with(home.clone(), home, HashMap::new(), now))
}

fn run<F: std::future::Future<Output = Result<Value, CoreError>>>(
    f: F,
) -> Result<Value, CoreError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

fn register(ctx: &Ctx, kind: &str, notifier: bool) -> String {
    let reply = client_ops::call(
        ctx,
        "client.register",
        json!({"kind": kind, "version": "1", "notifier": notifier}),
    )
    .unwrap();
    reply["client_id"].as_str().unwrap().to_owned()
}

fn health(ctx: &Ctx) -> Value {
    serde_json::from_slice(&std::fs::read(health_path(ctx)).unwrap()).unwrap()
}

fn error(result: Result<Value, CoreError>) -> (Code, String) {
    let e = result.unwrap_err();
    (e.code, e.message)
}

#[test]
fn test_needs_a_live_desktop_that_presents_banners() {
    let (_dir, ctx) = ctx(1000.0);
    let (code, message) = error(run(notifications_test(&ctx, json!({}))));
    assert_eq!(
        (code, message.as_str()),
        (Code::Unavailable, "The pacer app isn't open")
    );
    register(&ctx, "desktop", false);
    let (code, message) = error(run(notifications_test(&ctx, json!({}))));
    assert_eq!(
        (code, message.as_str()),
        (Code::Unavailable, "macOS blocks pacer notifications")
    );
    assert!(!health_path(&ctx).exists());
}

#[test]
fn test_writes_the_handle_then_publishes_one_notify_event() {
    let (_dir, ctx) = ctx(1000.0);
    let id = register(&ctx, "desktop", true);
    let reply = run(notifications_test(&ctx, json!(null))).unwrap();
    let key = reply["key"].as_str().unwrap();
    assert!(key.starts_with("test:"));
    assert_eq!(
        (reply["client_id"].as_str(), reply["sent_at"].as_u64()),
        (Some(id.as_str()), Some(1000))
    );
    let stored = health(&ctx);
    assert_eq!(
        stored,
        json!({"key": key, "client_id": id, "sent_at": 1000})
    );
    let outbox = pacer_store::read_outbox_since(&ctx, 0.0).unwrap();
    assert_eq!(outbox.len(), 1);
    let data = &outbox[0]["envelope"]["data"];
    assert_eq!(
        (data["kind"].as_str(), data["id"].as_str()),
        (Some("notify"), Some(key))
    );
    assert_eq!(data["value"]["recipients"], json!([id]));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(health_path(&ctx))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn a_new_test_clears_the_previous_ack_and_keeps_other_fields() {
    let (_dir, ctx) = ctx(1000.0);
    let id = register(&ctx, "desktop", true);
    let first = run(notifications_test(&ctx, json!({}))).unwrap();
    run(notifications_ack(
        &ctx,
        json!({"client_id": id, "key": first["key"], "delivered": true}),
    ))
    .unwrap();
    assert_eq!(health(&ctx)["delivered"], true);
    let second = run(notifications_test(&ctx, json!({}))).unwrap();
    let stored = health(&ctx);
    assert_eq!(stored["key"], second["key"]);
    assert!(stored.get("acked_at").is_none() && stored.get("delivered").is_none());
    assert_eq!(stored["last_ok_at"], 1000);
}

#[test]
fn ack_records_the_pending_test_and_refuses_strangers() {
    let (_dir, ctx) = ctx(1000.0);
    let other = register(&ctx, "desktop", true);
    // The newest desktop that presents banners is the one a test targets.
    let id = register(&ctx, "desktop", true);
    let tui = register(&ctx, "tui", true);
    let key = run(notifications_test(&ctx, json!({}))).unwrap()["key"].clone();
    let ack = |client: &str, key: Value, delivered: bool, extra: Value| {
        let mut p = json!({"client_id": client, "key": key, "delivered": delivered});
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        run(notifications_ack(&ctx, p))
    };
    let (code, message) = error(ack("nobody", key.clone(), true, json!({})));
    assert_eq!(
        (code, message.as_str()),
        (
            Code::NotAllowed,
            "notifications.ack requires a live desktop client"
        )
    );
    assert_eq!(
        error(ack(&tui, key.clone(), true, json!({}))).0,
        Code::NotAllowed
    );
    let (code, message) = error(ack(&other, key.clone(), true, json!({})));
    assert_eq!(
        (code, message.as_str()),
        (Code::NotAllowed, "notifications.ack client mismatch")
    );
    assert!(health(&ctx).get("acked_at").is_none());
    // A stale key from the other desktop only notes the delivery.
    ack(&other, json!("stale"), true, json!({})).unwrap();
    assert!(health(&ctx).get("acked_at").is_none());
    assert_eq!(health(&ctx)["last_ok_at"], 1000);
    assert_eq!(
        ack(
            &id,
            key,
            false,
            json!({"error": "a\u{7}b\u{9f}\u{1b}[31mc"})
        )
        .unwrap(),
        json!({"ok": true})
    );
    let stored = health(&ctx);
    assert_eq!(
        (stored["acked_at"].as_u64(), stored["delivered"].as_bool()),
        (Some(1000), Some(false))
    );
    assert_eq!(
        stored["last_error"],
        json!({"at": 1000, "message": "ab[31mc"})
    );
    ack(&id, json!("k2"), false, json!({"error": null})).unwrap();
    assert_eq!(health(&ctx)["last_error"]["message"], "delivery failed");
    ack(&id, json!("k3"), false, json!({"error": ""})).unwrap();
    assert_eq!(health(&ctx)["last_error"]["message"], "");
}

#[test]
fn ack_and_request_validate_params_as_zod_does() {
    let (_dir, ctx) = ctx(1000.0);
    let message = |p: Value| error(run(notifications_ack(&ctx, p))).1;
    assert_eq!(
        message(json!({})),
        "client_id: Invalid input: expected string, received undefined; key: Invalid input: expected string, received undefined; delivered: Invalid input: expected boolean, received undefined"
    );
    assert_eq!(
        message(json!({"client_id": "", "key": "k", "delivered": "y", "error": 5})),
        "client_id: Too small: expected string to have >=1 characters; delivered: Invalid input: expected boolean, received string; error: Invalid input: expected string, received number"
    );
    assert_eq!(
        message(
            json!({"client_id": "c".repeat(129), "key": "k".repeat(513), "delivered": true, "error": "e".repeat(513)})
        ),
        "client_id: Too big: expected string to have <=128 characters; key: Too big: expected string to have <=512 characters; error: Too big: expected string to have <=512 characters"
    );
    assert_eq!(
        error(run(notifications_ack(&ctx, json!(5)))).1,
        "params: Invalid input: expected object, received number"
    );
    let wait = |p: Value| error(run(notifications_request(&ctx, p))).1;
    assert_eq!(
        wait(json!({"wait_s": 1.5})),
        "wait_s: Invalid input: expected int, received number"
    );
    assert_eq!(
        wait(json!({"wait_s": -1})),
        "wait_s: Too small: expected number to be >=0"
    );
    assert_eq!(
        wait(json!({"wait_s": 26})),
        "wait_s: Too big: expected number to be <=25"
    );
    assert_eq!(
        wait(json!({"wait_s": "a"})),
        "wait_s: Invalid input: expected number, received string"
    );
    assert_eq!(
        wait(json!({"wait_s": null})),
        "wait_s: Invalid input: expected number, received null"
    );
}

#[test]
fn request_targets_the_newest_live_desktop_and_reports_its_permission() {
    let (_dir, ctx) = ctx(1000.0);
    let (code, message) = error(run(notifications_request(&ctx, json!({"wait_s": 0}))));
    assert_eq!(
        (code, message.as_str()),
        (Code::Unavailable, "The pacer app isn't open")
    );
    register(&ctx, "desktop", true);
    let id = register(&ctx, "desktop", false);
    let silent = run(notifications_request(&ctx, json!({"x": 1, "wait_s": 0}))).unwrap();
    assert_eq!(silent, json!({"client_id": id}));
    client_ops::call(
        &ctx,
        "client.heartbeat",
        json!({"client_id": id, "notification_permission": "denied"}),
    )
    .unwrap();
    let answered = run(notifications_request(&ctx, json!({}))).unwrap();
    assert_eq!(answered, json!({"client_id": id, "permission": "denied"}));
    let outbox = pacer_store::read_outbox_since(&ctx, 0.0).unwrap();
    let data = &outbox[0]["envelope"]["data"];
    assert_eq!(data["kind"], "control");
    assert_eq!(
        data["value"],
        json!({"action": "notifications.request", "recipients": [id], "client_id": id})
    );
    assert!(
        data["id"]
            .as_str()
            .unwrap()
            .starts_with("notifications.request:")
    );
}
