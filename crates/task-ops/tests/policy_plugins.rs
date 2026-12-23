//! Which stored grants the doors with no service refuse for (`core_on::policy_plugins`).
#![allow(clippy::unwrap_used)]
use pacer_foundation::Ctx;
use pacer_task_ops::core_on::policy_plugins;

/// A grant stored for a bundled plugin's id is no policy plugin; one for an installed plugin may be.
#[test]
fn a_bundled_grant_is_no_policy_plugin() {
    let home = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        home.path().into(),
        home.path().into(),
        Default::default(),
        1.0,
    );
    let asked = |grants: &str| {
        let text = format!(
            "planner: claude-code\naccounts:\n  claude: {{kind: claude}}\nrunners:\n  claude-code: {{}}\nplugins:\n  installed:\n{grants}"
        );
        std::fs::write(home.path().join("strategy.yaml"), text).unwrap();
        policy_plugins(&ctx)
    };
    let grant = |id: &str, policy: &str| {
        format!("    {id}: {{version: 1.0.0, capabilities: [log]{policy}}}\n")
    };
    let bundled = grant("pacer-notify", "") + &grant("pacer-endpoints", ", policy: true");
    assert!(!asked(&bundled));
    for policy in ["", ", policy: true"] {
        assert!(
            asked(&(bundled.clone() + &grant("fx-policy", policy))),
            "{policy}"
        );
    }
}
