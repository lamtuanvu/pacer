#![allow(clippy::unwrap_used)]
use super::*;

#[test]
fn planners_are_local_planner_agents() {
    for id in ["codex", "codex#work", "cursor@local", "opencode#a-1@local"] {
        assert!(local_planner(id), "{id}");
    }
    for id in [
        "agy",
        "codex@devbox",
        "codex#",
        "Codex",
        "codex#a#b",
        "nope",
    ] {
        assert!(!local_planner(id), "{id}");
    }
}

#[test]
fn starter_strategy_matches_the_accounts_schema() {
    let clis = BINS
        .iter()
        .map(|b| (*b, ["codex", "opencode", "ollama"].contains(b)))
        .collect();
    let d = Detection {
        clis,
        ollama: Some("qwen3:8b".into()),
        lmstudio: None,
    };
    assert_eq!(
        starter(&d, "claude-code"),
        "planner: claude-code\naccounts:\n  codex: {kind: codex, usage: quota, allow_paid: false}\n  ollama: {kind: endpoint, model: \"ollama/qwen3:8b\", usage: unmetered}\n  claude-code: {kind: claude, usage: quota}\n# To add opencode-go: use kind: endpoint, model: opencode-go/<model>,\n# usage: metered, and budget.weekly_tokens (e.g. budget: {weekly_tokens: 20M}).\npacing: {policy: priority, planner_reserve: 15}\nrouting:\n  - default: [codex, opencode#ollama]\n"
    );
}

struct NoEffects;

impl SetupEffects for NoEffects {
    fn call(&mut self, _: Value) -> pacer_foundation::api::OpFuture<'_> {
        Box::pin(async { Err(CoreError::new(Code::Unavailable, "no effects in this test")) })
    }
}

#[tokio::test]
async fn init_on_a_legacy_strategy_is_refused_with_the_migrate_hint_and_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = "planner: claude-code\nproviders:\n  claude-code: {}\n";
    std::fs::write(dir.path().join("strategy.yaml"), legacy).unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().into(),
        Default::default(),
        0.0,
    );
    let error = setup_init(&ctx, json!({"planner": "codex"}), &mut NoEffects)
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::InvalidInput, "{error:?}");
    assert!(error.message.contains("legacy"), "{error:?}");
    assert!(
        error
            .hint
            .as_deref()
            .is_some_and(|h| h.contains("pacer config migrate")),
        "{error:?}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("strategy.yaml")).unwrap(),
        legacy
    );
}
