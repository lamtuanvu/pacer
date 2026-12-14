#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Host reachability for routing: cache, freshness, exclusion text.

mod common;

use common::Stub;
use pacer_routing::support::HostRunner;
use pacer_ssh::reach::{SshHosts, read_reachability, record_reachability};
use serde_json::json;

fn hosts(stub: &Stub, paused: bool) -> SshHosts {
    SshHosts::new(
        &stub.ctx,
        &json!({"box": {"ssh": "dev@box.example", "paused": paused}, "gone": {"ssh": "dev@gone.example"}}),
    )
}

#[test]
fn a_reachable_host_is_probed_once_then_served_from_the_cache() {
    let stub = Stub::new("probe");
    let hosts = hosts(&stub, false);
    assert_eq!(hosts.exclusion("box"), None);
    assert_eq!(stub.calls().len(), 1);
    assert_eq!(hosts.exclusion("box"), None);
    assert_eq!(stub.calls().len(), 1, "a fresh reading is not probed again");
    let reading = read_reachability(&stub.ctx, "box", "dev@box.example").unwrap();
    assert!(reading.reachable && reading.failures == 0);
}

#[test]
fn an_unreachable_host_is_excluded_and_counts_failures() {
    let stub = Stub::new("255");
    let hosts = hosts(&stub, false);
    assert_eq!(
        hosts.exclusion("box").as_deref(),
        Some("host box unreachable")
    );
    let reading = read_reachability(&stub.ctx, "box", "dev@box.example").unwrap();
    assert!(!reading.reachable && reading.failures == 1);
    // A stale reading is probed again and the failure count carries on.
    let old = record_reachability(&stub.ctx, "box", "dev@box.example", false, 1.0);
    assert_eq!(old.failures, 2);
    assert_eq!(
        hosts.exclusion("box").as_deref(),
        Some("host box unreachable")
    );
    assert_eq!(
        read_reachability(&stub.ctx, "box", "dev@box.example")
            .unwrap()
            .failures,
        3
    );
}

#[test]
fn paused_and_unknown_hosts_are_excluded_without_a_call() {
    let stub = Stub::new("probe");
    let paused = hosts(&stub, true);
    assert_eq!(paused.exclusion("box").as_deref(), Some("box paused"));
    assert_eq!(
        paused.exclusion("nowhere").as_deref(),
        Some("unknown host nowhere")
    );
    assert!(stub.calls().is_empty());
}

#[test]
fn probing_many_hosts_records_each_and_skips_paused_ones() {
    let stub = Stub::new("probe");
    let all = hosts(&stub, false);
    let readings = all.probe_all(&["box", "gone", "missing"]);
    assert_eq!(readings.len(), 2);
    assert!(readings.iter().all(|(_, r)| r.reachable));
    let paused = hosts(&stub, true);
    assert_eq!(paused.probe_all(&["box"]).len(), 0);
}

#[test]
fn a_changed_target_invalidates_the_reading() {
    let stub = Stub::new("probe");
    record_reachability(&stub.ctx, "box", "old@box.example", true, 999.0);
    assert!(read_reachability(&stub.ctx, "box", "dev@box.example").is_none());
}
