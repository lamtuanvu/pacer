//! Which stored grants count as a policy plugin when no service can ask one.
#![allow(clippy::unwrap_used)]
use pacer_foundation::Ctx;
use pacer_lifecycle::policy::gate;

/// With no service nobody can be asked: a grant that may be a policy closes a closed policy, and one
/// for a bundled plugin does not.
#[test]
fn with_no_service_a_bundled_grant_is_no_policy() {
    let home = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        home.path().into(),
        home.path().into(),
        Default::default(),
        1.0,
    );
    let snapshot = |grants: &str| {
        let text = format!(
            "planner: claude-code\naccounts:\n  claude: {{kind: claude}}\nrunners:\n  claude-code: {{}}\nplugins:\n  policy: {{mode: closed}}\n  installed:\n{grants}"
        );
        std::fs::write(home.path().join("strategy.yaml"), text).unwrap();
        gate(&ctx).snapshot.installed
    };
    let grant = |id: &str, policy: &str| {
        format!("    {id}: {{version: 1.0.0, capabilities: [log]{policy}}}\n")
    };
    let bundled = grant("pacer-notify", "") + &grant("pacer-endpoints", ", policy: true");
    assert_eq!(snapshot(&bundled), Vec::<String>::new());
    for policy in ["", ", policy: true"] {
        let real = bundled.clone() + &grant("fx-policy", policy);
        assert_eq!(snapshot(&real), ["fx-policy"], "{policy}");
    }
    let off = grant("fx-policy", ", policy: false");
    assert_eq!(snapshot(&off), Vec::<String>::new());
}
