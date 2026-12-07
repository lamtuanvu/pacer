//! Pins the Rust plugin host's observation event list to the generated
//! plugin-policy-protocol contract. The host's `POLICY_EVENT_TYPES` is the set
//! of v3 events plugins may subscribe to; it must never drift from the
//! generated enum that ships in the plugin policy protocol.
#![allow(clippy::expect_used, clippy::unwrap_used)]
use pacer_plugin_host::{
    EventBatch, EventSubscription, POLICY_EVENT_TYPES, ReadContext, ReadOwner, parse_manifest,
};
use pacer_plugin_policy_protocol::CapabilityEventsSubscribeParamsTypesItem;
use serde_json::json;
use std::{str::FromStr, sync::Arc};

#[test]
fn host_observation_types_are_generated_policy_event_types() {
    // Every host-observable event name must be a valid generated event type.
    for event in POLICY_EVENT_TYPES {
        let parsed = CapabilityEventsSubscribeParamsTypesItem::from_str(event);
        assert!(
            parsed.is_ok(),
            "host event type {event:?} is not a generated policy event type"
        );
    }
}

#[test]
fn host_observation_types_cover_the_generated_control_discovery_and_terminal_events() {
    // `control`, `discovery.found`, `terminal` and the canvas kinds were added as v3 events;
    // the host must accept them like the TypeScript host so behavior does not diverge per host.
    for event in [
        "control",
        "discovery.found",
        "terminal",
        "canvas_project",
        "canvas_board",
        "canvas_comment",
        "canvas_attachment",
    ] {
        assert!(
            POLICY_EVENT_TYPES.contains(&event),
            "host observation list must include {event:?}"
        );
    }
}

#[test]
fn plugins_get_no_comment_text() {
    let manifest = parse_manifest(json!({"id":"fx-observe","version":"1.0.0","publisher":"test","host":">=1.10.0","contributes":{"policy":{}},"capabilities":[{"name":"events.subscribe"}]})).unwrap();
    let context = ReadContext {
        home: "/fixture".into(),
        pacer_home: "/fixture/state".into(),
        env: Default::default(),
        now: 1.0,
    };
    let grants = ["events.subscribe".to_owned()];
    let owner = ReadOwner::new(context, &manifest, &grants, Arc::new(|| true)).unwrap();
    let mut subscription =
        EventSubscription::new(owner, &["canvas_comment".to_owned()], 0).unwrap();
    let data = json!({"id":"cth_aaaaaaaaaa","projectId":"cnv_aaaaaaaaaa","state":"open","delivery":"queued","rev":3});
    let mut thread = data.clone();
    thread["comments"] = json!([{"text":"secret"}]);
    thread["anchor"] = json!({"text":"secret"});
    subscription
        .pump(EventBatch {
            events: vec![json!({"seq":1,"at":1.0,"type":"canvas_comment","data":thread})],
            last: 1,
            reset: false,
        })
        .unwrap();
    let event = subscription.next_delivery().unwrap().unwrap();
    assert_eq!(event["data"], data);
}
