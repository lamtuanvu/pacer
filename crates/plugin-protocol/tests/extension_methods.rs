#[test]
fn extension_methods_carry_their_ts_deadlines() {
    use pacer_plugin_protocol::extension_method;
    assert_eq!(
        extension_method("ui.render").map(|m| m.deadline_ms),
        Some(2_000)
    );
    assert_eq!(
        extension_method("ui.action").map(|m| m.deadline_ms),
        Some(10_000)
    );
    assert_eq!(
        extension_method("decision.decide").map(|m| m.deadline_ms),
        Some(5_000)
    );
    assert!(extension_method("diagnostic.ping").is_some());
    assert!(extension_method("nope.nope").is_none());
}
