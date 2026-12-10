#![allow(clippy::unwrap_used)]
use super::*;
use crate::handover::{Handover, HandoverFuture, PairTarget, PairingHandler};
use crate::network_ops::discovery_network_set;
use std::fs;

const ID: &str = "abcdefghijklmnopqrstuvwxyz";
const NET: &str = "0123456789abcdef0123456789abcdef";

fn ctx(dir: &tempfile::TempDir) -> Ctx {
    Ctx::with(
        dir.path().into(),
        dir.path().into(),
        Default::default(),
        1000.0,
    )
}

fn write(dir: &tempfile::TempDir, text: &str) {
    fs::create_dir_all(dir.path().join("discovery")).unwrap();
    fs::write(dir.path().join("discovery/state.json"), text).unwrap();
}

fn read(dir: &tempfile::TempDir) -> String {
    fs::read_to_string(dir.path().join("discovery/state.json")).unwrap()
}

fn found() -> Value {
    json!({
        "rev": 4, "networksRev": 2, "enabled": true, "extra": "kept",
        "networks": {NET: {"label": "Home", "advertise": null, "discoveryId": ID, "muted": false}},
        "silenced": {}, "seen": {ID: {"discoveryId": ID, "name": "peer", "network": NET, "lastSeen": 5}},
        "prompts": [1]
    })
}

async fn error(future: OpFuture<'_>) -> (Code, String) {
    let error = future.await.unwrap_err();
    (error.code, error.message)
}

#[tokio::test]
async fn set_creates_state_and_counts_settings_revisions() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    // A home that never had a state file has discovery on (ADR 0013), so turning it on moves no network setting.
    let value = discovery_set(&c, json!({"enabled": true})).await.unwrap();
    assert_eq!(value, json!({"enabled": true, "rev": 1, "networksRev": 0}));
    assert_eq!(
        read(&dir),
        "{\n  \"rev\": 1,\n  \"networksRev\": 0,\n  \"enabled\": true,\n  \"networks\": {},\n  \"silenced\": {},\n  \"seen\": {},\n  \"prompts\": []\n}\n"
    );
    // The same value moves rev but not networksRev.
    let value = discovery_set(&c, json!({"enabled": true, "expect_rev": 0}))
        .await
        .unwrap();
    assert_eq!(value, json!({"enabled": true, "rev": 2, "networksRev": 0}));
    // Turning it off is a settings change; a client still holding the old revision conflicts.
    let value = discovery_set(&c, json!({"enabled": false, "expect_rev": 0}))
        .await
        .unwrap();
    assert_eq!(value, json!({"enabled": false, "rev": 3, "networksRev": 1}));
    let stale = discovery_set(&c, json!({"enabled": true, "expect_rev": 0}))
        .await
        .unwrap_err();
    assert_eq!(stale.code, Code::Conflict);
    assert_eq!(
        stale.message,
        "Discovery settings changed in another client"
    );
    assert_eq!(stale.hint.as_deref(), Some("Reload and try again."));
}

#[tokio::test]
async fn a_fresh_home_has_discovery_on_and_a_file_can_turn_it_off() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(read_state(&ctx(&dir)).doc["enabled"], true);
    write(&dir, r#"{"rev":2}"#);
    assert_eq!(read_state(&ctx(&dir)).doc["enabled"], true);
    write(&dir, r#"{"rev":2,"enabled":false}"#);
    assert_eq!(read_state(&ctx(&dir)).doc["enabled"], false);
}

#[tokio::test]
async fn set_preserves_unknown_fields_and_recovers_corrupt_documents() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    write(&dir, r#"{"extra":1,"enabled":"no","corrupt":true,"rev":7}"#);
    discovery_set(&c, json!({"enabled": true})).await.unwrap();
    let doc: Value = serde_json::from_str(&read(&dir)).unwrap();
    let keys: Vec<_> = doc.as_object().unwrap().keys().cloned().collect();
    assert_eq!(
        keys,
        [
            "rev",
            "networksRev",
            "enabled",
            "networks",
            "silenced",
            "seen",
            "prompts",
            "extra"
        ]
    );
    assert_eq!(doc["rev"], json!(8));
    assert_eq!(doc["networksRev"], json!(0));
    write(&dir, "[]");
    let value = discovery_set(&c, json!({"enabled": true})).await.unwrap();
    assert_eq!(value, json!({"enabled": true, "rev": 1, "networksRev": 1}));
}

#[tokio::test]
async fn respond_silences_ignores_and_mutes() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    write(&dir, &serde_json::to_string(&found()).unwrap());
    let ok = json!({"ok": true});
    let later = json!({"discoveryId": ID, "action": "later"});
    assert_eq!(discovery_respond(&c, later).await.unwrap(), ok);
    let doc: Value = serde_json::from_str(&read(&dir)).unwrap();
    let until = doc["silenced"][ID].as_i64().unwrap();
    assert!((until - unix_now() as i64 - SILENCE_LATER_S).abs() <= 2);
    assert_eq!(doc["networksRev"], json!(2));
    let ignore = json!({"discoveryId": ID, "action": "ignore"});
    discovery_respond(&c, ignore).await.unwrap();
    let mute = json!({"discoveryId": ID, "action": "mute-network"});
    discovery_respond(&c, mute).await.unwrap();
    let doc: Value = serde_json::from_str(&read(&dir)).unwrap();
    assert_eq!(doc["silenced"][ID], json!("forever"));
    assert_eq!(doc["networks"][NET]["muted"], json!(true));
    assert_eq!(doc["rev"], json!(7));
    assert_eq!(doc["networksRev"], json!(3));
    let missing = json!({"discoveryId": "a".repeat(26), "action": "later"});
    assert_eq!(
        error(discovery_respond(&c, missing)).await,
        (
            Code::NotFound,
            "That machine is no longer in the list.".into()
        )
    );
}

#[tokio::test]
async fn params_match_zod_issue_text() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let cases = [
        (
            "discovery.set",
            json!({}),
            "enabled: Invalid input: expected boolean, received undefined",
        ),
        (
            "discovery.set",
            json!({"enabled": 1, "expect_rev": -1.5}),
            "enabled: Invalid input: expected boolean, received number; expect_rev: Invalid input: expected int, received number",
        ),
        (
            "discovery.set",
            json!({"enabled": true, "expect_rev": 1e300, "x": 1}),
            "expect_rev: Too big: expected int to be <=9007199254740991; expect_rev: Too big: expected int to be <=9007199254740991",
        ),
        (
            "discovery.set",
            json!({"enabled": true, "expect_rev": -9007199254740992.0}),
            "expect_rev: Too small: expected int to be >=-9007199254740991; expect_rev: Too small: expected number to be >=0; expect_rev: Too small: expected int to be >=-9007199254740991",
        ),
        (
            "discovery.set",
            json!({"enabled": true, "expect_rev": null}),
            "expect_rev: Invalid input: expected number, received null",
        ),
        (
            "discovery.respond",
            json!({"discoveryId": "A", "action": 5}),
            "discoveryId: Invalid string: must match pattern /^[a-z2-7]{26}$/; action: Invalid option: expected one of \"pair\"|\"later\"|\"ignore\"|\"mute-network\"",
        ),
        (
            "discovery.respond",
            json!("x"),
            "params: Invalid input: expected object, received string",
        ),
    ];
    for (op, params, message) in cases {
        let future = if op == "discovery.set" {
            discovery_set(&c, params)
        } else {
            discovery_respond(&c, params)
        };
        assert_eq!(error(future).await, (Code::InvalidInput, message.into()));
    }
    assert!(!dir.path().join("discovery").exists());
}

#[tokio::test]
async fn an_unreadable_file_fails_closed_naming_the_file_and_only_the_switch_replaces_it() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    for text in [
        "{",
        "[]",
        "null",
        "{\"rev\":\"1\"}",
        "{\"networks\":[]}",
        "{\"prompts\":{}}",
    ] {
        write(&dir, text);
        let mute = json!({"discoveryId": ID, "action": "later"});
        let (code, message) = error(discovery_respond(&c, mute)).await;
        assert_eq!(
            code,
            Code::NotFound,
            "{text}: nothing is seen in an unreadable file"
        );
        let (code, message2) = error(Box::pin(discovery_network_set(
            &c,
            json!({"network": NET, "advertise": true, "expect_rev": 0}),
        )))
        .await;
        assert_eq!(code, Code::Conflict, "{text}");
        assert!(message2.contains("discovery/state.json"), "{message2}");
        let _ = message;
        assert_eq!(read(&dir), text, "{text}: not overwritten");
    }
    write(&dir, "{");
    discovery_set(&c, json!({"enabled": true})).await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&read(&dir)).unwrap()["enabled"],
        true
    );
}

struct Accepting(&'static str);
impl PairingHandler for Accepting {
    fn hand_over(&self, target: PairTarget, _budget: std::time::Duration) -> HandoverFuture<'_> {
        Box::pin(async move {
            assert_eq!(
                (target.discovery_id.as_str(), target.name.as_str()),
                (ID, "peer")
            );
            Handover {
                handed_over: !self.0.is_empty(),
                plugin: (!self.0.is_empty()).then(|| self.0.to_owned()),
            }
        })
    }
}

#[tokio::test]
async fn pair_without_a_handler_is_unavailable_with_a_hint_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let text = serde_json::to_string(&found()).unwrap();
    write(&dir, &text);
    let pair = json!({"discoveryId": ID, "action": "pair"});
    let error = respond(&c, pair, None).await.unwrap_err();
    assert_eq!(error.code, Code::Unavailable);
    assert!(error.hint.is_some_and(|h| h.contains("plugin")));
    assert_eq!(read(&dir), text, "the prompt stays open");
}

#[tokio::test]
async fn pair_hands_over_to_the_handler_and_records_it_only_when_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    write(&dir, &serde_json::to_string(&found()).unwrap());
    let pair = json!({"discoveryId": ID, "action": "pair"});
    let declined = respond(&c, pair.clone(), Some(std::sync::Arc::new(Accepting(""))))
        .await
        .unwrap();
    assert_eq!(
        declined,
        json!({"ok": true, "pairing": {"handedOver": false}})
    );
    assert!(
        serde_json::from_str::<Value>(&read(&dir)).unwrap()["seen"][ID]
            .get("handedOverAt")
            .is_none()
    );
    let accepted = respond(&c, pair, Some(std::sync::Arc::new(Accepting("good"))))
        .await
        .unwrap();
    assert_eq!(
        accepted,
        json!({"ok": true, "pairing": {"handedOver": true, "plugin": "good"}})
    );
    assert!(
        serde_json::from_str::<Value>(&read(&dir)).unwrap()["seen"][ID]["handedOverAt"].is_i64()
    );
}

#[tokio::test]
async fn two_answers_from_one_revision_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    write(&dir, &serde_json::to_string(&found()).unwrap());
    let both = [
        json!({"network": NET, "advertise": true, "expect_rev": 2}),
        json!({"network": NET, "advertise": false, "expect_rev": 2}),
    ];
    let (a, b) = tokio::join!(
        discovery_network_set(&c, both[0].clone()),
        discovery_network_set(&c, both[1].clone())
    );
    let results = [a, b];
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    let loser = results.into_iter().find_map(Result::err).unwrap();
    assert_eq!(loser.code, Code::Conflict);
    assert_eq!(
        loser.data.as_ref().map(|d| d["expected"].clone()),
        Some(json!(2))
    );
}
