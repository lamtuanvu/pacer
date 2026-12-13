#![allow(clippy::unwrap_used)]
use super::*;
use crate::network::{TEST_PROBE, record_radio_contact};
use std::fs;

const PEER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbb";
const PEER2: &str = "cccccccccccccccccccccccccc";

fn ctx(dir: &tempfile::TempDir) -> Ctx {
    Ctx::with(
        dir.path().into(),
        dir.path().into(),
        Default::default(),
        10_000.0,
    )
}

fn write(dir: &tempfile::TempDir, value: &Value) {
    fs::create_dir_all(dir.path().join("discovery")).unwrap();
    fs::write(dir.path().join("discovery/state.json"), value.to_string()).unwrap();
}

fn state(dir: &tempfile::TempDir) -> Value {
    serde_json::from_slice(&fs::read(dir.path().join("discovery/state.json")).unwrap()).unwrap()
}

fn net(key: &str) -> NetworkInfo {
    NetworkInfo {
        key: key.into(),
        label: "Home".into(),
        iface: "en0".into(),
        group: None,
        kind: "mac",
        gw: "192.168.1.1".into(),
        continues: vec![],
    }
}

fn v4() -> Option<(Ipv4Addr, Ipv4Addr)> {
    Some((
        Ipv4Addr::new(192, 168, 1, 10),
        Ipv4Addr::new(255, 255, 255, 0),
    ))
}

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn on(dir: &tempfile::TempDir) {
    if !dir.path().join("discovery/state.json").exists() {
        write(
            dir,
            &json!({"rev": 0, "networksRev": 0, "enabled": true, "networks": {}, "silenced": {}, "seen": {}, "prompts": []}),
        );
    }
}

fn config(c: &Ctx, name: &str) -> Value {
    radio_config(c, Some(net(KEY)), v4(), "1.2.3", |_| Some(name.into()))
}

#[test]
fn a_new_network_is_recorded_unanswered_and_neither_advertised_nor_named() {
    let _guard = TEST_PROBE.blocking_lock();
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    on(&dir);
    let out = config(&c, "studio");
    assert_eq!(out["listen"], true);
    assert_eq!(out["advertise"], Value::Null);
    assert_eq!(out["iface"], "en0");
    assert_eq!(out["ifaceAddr"], "192.168.1.10");
    let s = state(&dir);
    assert_eq!(s["networks"][KEY]["advertise"], Value::Null);
    assert_eq!(
        s["networks"][KEY]["discoveryId"].as_str().map(str::len),
        Some(26)
    );
    assert_eq!(
        s["networksRev"], 1,
        "a new network moves the settings revision"
    );
    assert_eq!(s["rev"], 1);
    assert_eq!(radio_network().map(|n| n.key).as_deref(), Some(KEY));
    // The second pull records nothing new.
    config(&c, "studio");
    assert_eq!(state(&dir)["rev"], s["rev"]);
}

#[test]
fn only_an_approved_network_advertises_and_only_id_name_and_version() {
    let _guard = TEST_PROBE.blocking_lock();
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    on(&dir);
    config(&c, "studio");
    let mut s = state(&dir);
    let id = s["networks"][KEY]["discoveryId"].clone();
    s["networks"][KEY]["advertise"] = json!(false);
    write(&dir, &s);
    assert_eq!(config(&c, "studio")["advertise"], Value::Null);
    s["networks"][KEY]["advertise"] = json!(true);
    write(&dir, &s);
    let out = config(&c, "stu\u{202e}dio\u{0}");
    assert_eq!(
        out["advertise"],
        json!({"instance": id, "port": 9, "txt": {"id": id, "name": "studio", "v": "1.2.3"}})
    );
}

#[test]
fn off_or_unreadable_or_without_a_network_the_radio_does_nothing() {
    let _guard = TEST_PROBE.blocking_lock();
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    // A fresh home has discovery on (ADR 0013): it listens, records the network unanswered, advertises nothing.
    let fresh = config(&c, "studio");
    assert_eq!(
        (
            fresh["enabled"].clone(),
            fresh["listen"].clone(),
            fresh["advertise"].clone()
        ),
        (json!(true), json!(true), Value::Null)
    );
    write(&dir, &json!({"rev": 3, "enabled": false}));
    let off = config(&c, "studio");
    assert_eq!(
        (
            off["enabled"].clone(),
            off["listen"].clone(),
            off["iface"].clone()
        ),
        (json!(false), json!(false), Value::Null)
    );
    assert!(radio_network().is_none());
    write(&dir, &json!({"rev": 3}));
    let none = radio_config(&c, None, None, "1", |_| Some("x".into()));
    assert_eq!(
        (none["enabled"].clone(), none["listen"].clone()),
        (json!(true), json!(false))
    );
    fs::write(dir.path().join("discovery/state.json"), "{").unwrap();
    assert_eq!(config(&c, "studio")["enabled"], false);
    assert_eq!(
        fs::read(dir.path().join("discovery/state.json")).unwrap(),
        b"{",
        "not overwritten"
    );
}

fn obs(id: &str, name: Value) -> Value {
    json!({"id": id, "name": name, "v": "9", "h": ""})
}

#[test]
fn observations_are_sanitized_cut_and_never_stored_raw() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let big = "x".repeat(10_240);
    let batch = vec![
        obs(PEER, json!("ev\u{202e}il\u{0}\nname")),
        json!({"id": PEER2, "name": big, "v": big, "h": big}),
        obs("not-an-id", json!("x")),
        json!({"id": 5}),
        json!("junk"),
    ];
    let out = record_observations(&c, &batch, Some(&net(KEY))).unwrap();
    assert_eq!(out.accepted, 2);
    let s = state(&dir);
    assert_eq!(s["seen"][PEER]["name"], "evilname");
    assert_eq!(s["seen"][PEER2]["name"].as_str().map(str::len), Some(64));
    assert_eq!(s["seen"][PEER2]["version"].as_str().map(str::len), Some(32));
    assert_eq!(s["seen"][PEER2]["hints"].as_str().map(str::len), Some(200));
    assert_eq!(s["seen"][PEER]["network"], KEY);
    assert!(
        !fs::read_to_string(dir.path().join("discovery/state.json"))
            .unwrap()
            .contains("\\u202e")
    );
    assert_eq!(out.events.len(), 2);
    assert_eq!(out.events[0]["data"]["name"], "evilname");
}

#[test]
fn a_machine_is_prompted_once_and_at_most_three_an_hour() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let ids = ["a", "b", "c", "d"].map(|ch| ch.repeat(26));
    let batch: Vec<Value> = ids.iter().map(|id| obs(id, json!("m"))).collect();
    let first = record_observations(&c, &batch, None).unwrap();
    assert_eq!(first.events.len(), 3, "the fourth waits for the hour");
    let again = record_observations(&c, &batch, None).unwrap();
    assert_eq!(
        again.events.len(),
        0,
        "the first three were prompted, the fourth is held back by the cap"
    );
    assert_eq!(state(&dir)["seen"][&ids[3]].get("promptedAt"), None);
}

#[test]
fn a_muted_network_a_silenced_machine_and_our_own_id_raise_no_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    write(
        &dir,
        &json!({
            "rev": 1, "networksRev": 1, "enabled": true,
            "networks": {KEY: {"label": "Home", "advertise": true, "discoveryId": PEER2, "muted": true}},
            "silenced": {}, "seen": {}, "prompts": []
        }),
    );
    let out = record_observations(
        &c,
        &[obs(PEER, json!("m")), obs(PEER2, json!("me"))],
        Some(&net(KEY)),
    )
    .unwrap();
    assert_eq!((out.accepted, out.events.len()), (1, 0));
    let s = state(&dir);
    assert!(
        s["seen"].get(PEER2).is_none(),
        "an advert we sent ourselves is not a peer"
    );
    assert!(s["seen"][PEER].get("promptedAt").is_none());
}

#[test]
fn an_unreadable_state_file_takes_no_observations_and_is_not_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    fs::create_dir_all(dir.path().join("discovery")).unwrap();
    fs::write(dir.path().join("discovery/state.json"), "{nope").unwrap();
    let out = record_observations(&c, &[obs(PEER, json!("m"))], None).unwrap();
    assert_eq!(out.accepted, 0);
    assert_eq!(
        fs::read(dir.path().join("discovery/state.json")).unwrap(),
        b"{nope"
    );
}

#[test]
fn the_network_question_is_open_only_while_the_radio_is_live_and_unanswered() {
    let _guard = TEST_PROBE.blocking_lock();
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    reset_radio_for_tests();
    on(&dir);
    config(&c, "studio");
    record_radio_contact();
    let q = open_network_question(&c).unwrap();
    assert_eq!(
        (q["key"].clone(), q["label"].clone(), q["name"].clone()),
        (json!(KEY), json!("Home"), json!("studio"))
    );
    let mut s = state(&dir);
    s["networks"][KEY]["advertise"] = json!(true);
    write(&dir, &s);
    assert!(open_network_question(&c).is_none());
}

#[test]
fn observations_queued_before_discovery_was_turned_off_record_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    write(
        &dir,
        &json!({"rev": 3, "networksRev": 1, "enabled": false, "networks": {}, "silenced": {}, "seen": {}, "prompts": []}),
    );
    let before = fs::read_to_string(dir.path().join("discovery/state.json")).unwrap();
    let got = record_observations(&c, &[obs(&"a".repeat(26), json!("m"))], None).unwrap();
    assert!(got.events.is_empty());
    assert_eq!(got.accepted, 0);
    assert_eq!(
        fs::read_to_string(dir.path().join("discovery/state.json")).unwrap(),
        before
    );
}

#[test]
fn a_home_with_no_state_file_has_discovery_on() {
    let dir = tempfile::tempdir().unwrap();
    let c = ctx(&dir);
    let got = record_observations(&c, &[obs(&"a".repeat(26), json!("m"))], None).unwrap();
    assert_eq!(got.events.len(), 1);
}
