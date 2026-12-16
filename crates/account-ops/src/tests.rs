#![allow(clippy::unwrap_used)]
use crate::{
    js::{REDACTIONS, redact, stringify},
    *,
};
use serde_json::json;
use std::{collections::HashMap, path::Path};

fn ctx(root: &Path) -> Ctx {
    Ctx {
        home: root.join("home"),
        pacer_home: root.join("pacer"),
        env: HashMap::new(),
        now: 1_000.0,
    }
}

fn strategy(ctx: &Ctx, text: &str) {
    std::fs::create_dir_all(&ctx.pacer_home).unwrap();
    std::fs::write(ctx.pacer_home.join("strategy.yaml"), text).unwrap();
}

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude:\n    kind: claude\n    usage: quota\n  ep:\n    kind: endpoint\n    usage: unmetered\n    connection:\n      api: openai-compatible\n      base_url: https://example.test/v1\n      key: env:EP_KEY\n      models: [{id: m1, context: 1000, output: 100, tools: true}]\n  idle:\n    kind: endpoint\n    source: opencode\n    provider: opencode-go\n    usage: metered\nrunners:\n  claude-code: {}\n";

#[test]
fn redactions_compile_and_mask_keys() {
    assert_eq!(REDACTIONS.len(), 4);
    let text = redact("Authorization: Bearer sk-abcdefghijklmnop123456");
    assert!(!text.contains("abcdefghijklmnop"), "{text}");
}

#[test]
fn stringify_matches_javascript() {
    let v = json!({"b": 1.5, "2": [true, null], "a": 1e21, "1": "x"});
    assert_eq!(
        stringify(&v, 0),
        r#"{"1":"x","2":[true,null],"b":1.5,"a":1e+21}"#
    );
}

#[tokio::test]
async fn remove_refuses_and_retires_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    strategy(&ctx, STRATEGY);
    let error = account_remove(&ctx, json!({"name": "claude"}))
        .await
        .unwrap_err();
    assert_eq!(error.message, "account claude is in use");
    let error = account_remove(&ctx, json!({"name": "nope"}))
        .await
        .unwrap_err();
    assert_eq!(error.message, "unknown account: nope");
    let error = account_remove(&ctx, json!({"name": "ep", "delete_home": true}))
        .await
        .unwrap_err();
    assert_eq!(
        error.message,
        "--delete-home is only available for pacer-managed accounts"
    );
    let reply = account_remove(&ctx, json!({"name": "ep"})).await.unwrap();
    assert_eq!(reply["removed"], true);
    assert!(reply["diff"].as_str().unwrap().contains("-  ep:"));
    let text = std::fs::read_to_string(ctx.pacer_home.join("strategy.yaml")).unwrap();
    assert!(!text.contains("  ep:"), "{text}");
    let evidence = std::fs::read_dir(ctx.pacer_home.join("state/evidence")).unwrap();
    assert_eq!(evidence.count(), 1);
}

#[tokio::test]
async fn refusals_cover_missing_accounts_and_keys() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    strategy(&ctx, STRATEGY);
    let error = account_test(&ctx, json!({"name": "claude"}))
        .await
        .unwrap_err();
    assert_eq!(error.message, "a configured endpoint account is required");
    let error = account_models(&ctx, json!({"name": "ep"}))
        .await
        .unwrap_err();
    assert!(error.message.starts_with("Key missing"));
    let error = account_usage_check(&ctx, json!({"account": "ep"}))
        .await
        .unwrap_err();
    assert!(error.message.starts_with("Unmetered"));
    let error = account_usage_check(&ctx, json!({"account": "claude"}))
        .await
        .unwrap_err();
    assert!(error.message.contains("consumes account quota"));
    let error = account_usage_check(&ctx, json!({"account": "idle"}))
        .await
        .unwrap_err();
    assert_eq!(
        error.message,
        "No executor on this account has a model yet, so it has no spend to check."
    );
    // A Claude add is native; a malformed one keeps TypeScript's Zod text.
    assert!(!account_stays_forwarded(
        &ctx,
        "account.add",
        &json!({"name": "x", "kind": "claude"})
    ));
    assert!(account_stays_forwarded(
        &ctx,
        "account.add",
        &json!({"name": "x", "kind": "claude", "home": ""})
    ));
}

#[tokio::test]
async fn endpoint_add_and_edit_write_strategy_and_state() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    strategy(&ctx, STRATEGY);
    let add = json!({"name": "ep2", "kind": "endpoint", "base_url": "https://e.test/v1",
        "key_source": "none", "models": [{"id": "m", "context": 1000, "output": 100, "tools": true}], "usage": "unmetered", "test": false});
    assert!(!account_stays_forwarded(&ctx, "account.add", &add));
    let reply = account_add(&ctx, add).await.unwrap();
    assert_eq!(reply["state"], "not_tested");
    assert_eq!(reply["runner"]["id"], "opencode#ep2");
    assert_eq!(reply["account"]["connection"]["key"], "present");
    let state = std::fs::read_to_string(ctx.pacer_home.join("endpoints/state.json")).unwrap();
    assert!(state.contains("\"ep2\""), "{state}");
    let edit = json!({"name": "ep2", "usage": "metered", "weekly_tokens": 5000});
    let reply = account_edit(&ctx, edit).await.unwrap();
    assert_eq!(reply["account"]["usage"], "metered");
    assert_eq!(reply["account"]["weeklyTokens"], 5000);
    let error = account_edit(&ctx, json!({"name": "claude"}))
        .await
        .unwrap_err();
    assert_eq!(error.message, "a configured endpoint account is required");
}

#[tokio::test]
async fn paid_overflow_returns_its_own_diff_and_executor_cannot_enable_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut ctx = ctx(dir.path());
    strategy(&ctx, STRATEGY);
    let before = std::fs::read(ctx.pacer_home.join("strategy.yaml")).unwrap();
    ctx.env.insert("PACER_ROLE".into(), "executor".into());
    let e = account_set(&ctx, json!({"name":"claude","allow_paid":true}))
        .await
        .unwrap_err();
    assert_eq!(e.code, pacer_foundation::api::Code::NotAllowed);
    assert_eq!(
        std::fs::read(ctx.pacer_home.join("strategy.yaml")).unwrap(),
        before
    );
    ctx.env.clear();
    let r = account_set(&ctx, json!({"name":"claude","allow_paid":true}))
        .await
        .unwrap();
    assert_eq!(r["previous"], false);
    assert_eq!(r["allowPaid"], true);
    assert!(r["diff"].as_str().unwrap().contains("allow_paid: true"));
    assert_eq!(
        account_set(&ctx, json!({"name":"claude","allow_paid":true}))
            .await
            .unwrap()["diff"],
        ""
    );
}

#[tokio::test]
async fn remove_key_only_when_explicit_and_in_the_owning_operation() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    strategy(&ctx, &STRATEGY.replace("key: env:EP_KEY", "key: file"));
    let secret = ctx.pacer_home.join("secrets");
    std::fs::create_dir_all(&secret).unwrap();
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(secret.join("ep.key"), "fixture-private").unwrap();
    std::fs::set_permissions(
        secret.join("ep.key"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let r = account_remove(&ctx, json!({"name":"ep","delete_key":true}))
        .await
        .unwrap();
    assert!(r["diff"].as_str().unwrap().contains("-  ep:"));
    assert!(!secret.join("ep.key").exists());
    assert!(!r.to_string().contains("fixture-private"));
}

/// R7a: every account write and read refuses a legacy `providers:` strategy as `config get|set`
/// do (`invalid_input`, the same text and the migration hint) and changes nothing.
#[tokio::test]
async fn a_legacy_providers_strategy_is_refused_like_config_get() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx(dir.path());
    let legacy = "planner: claude-code\nproviders:\n  claude-code: {}\n  codex: {}\n";
    strategy(&ctx, legacy);
    let endpoint = json!({"name": "ep2", "kind": "endpoint", "base_url": "https://e.test/v1",
        "key_source": "none", "models": [{"id": "m", "context": 1000, "output": 100, "tools": true}],
        "usage": "unmetered", "test": false});
    let refusals = [
        account_add(&ctx, json!({"name": "x", "kind": "claude"})).await,
        account_add(&ctx, endpoint).await,
        account_edit(&ctx, json!({"name": "ep", "usage": "metered"})).await,
        account_remove(&ctx, json!({"name": "codex"})).await,
        account_adopt(
            &ctx,
            json!({"name": "ext", "key_source": "file", "key": "sk-test-key"}),
        )
        .await,
        account_models(&ctx, json!({"name": "ep"})).await,
        account_test(&ctx, json!({"name": "ep"})).await,
    ];
    for refusal in refusals {
        let error = refusal.unwrap_err();
        assert_eq!(error.code, Code::InvalidInput, "{error:?}");
        assert!(
            error
                .message
                .contains("the legacy `providers:` schema is no longer supported"),
            "{error:?}"
        );
        assert_eq!(
            error.hint.as_deref(),
            Some(pacer_config::strategy::LEGACY_HINT),
            "{error:?}"
        );
    }
    let kept = std::fs::read_to_string(ctx.pacer_home.join("strategy.yaml")).unwrap();
    assert_eq!(kept, legacy);
}
