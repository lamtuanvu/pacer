#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The endpoint account environment: the config path is plain, the key is a secret only.
use super::account_env;
use pacer_foundation::Ctx;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;

const KEY: &str = "sk-endpoint-0123456789SECRET";
const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  ep:\n    kind: endpoint\n    usage: unmetered\n    connection:\n      api: openai-compatible\n      base_url: https://example.test/v1\n      key: file\n      models: [{id: m1, context: 1000, output: 100, tools: true}]\nrunners:\n  claude-code: {}\n  \"opencode#ep\": {model: pacer-ep/m1}\nrouting:\n  - default: [claude-code]\n";

fn home(with_key: bool) -> (tempfile::TempDir, Ctx, Value) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    std::fs::write(home.join("strategy.yaml"), STRATEGY).unwrap();
    if with_key {
        std::fs::create_dir_all(home.join("secrets")).unwrap();
        std::fs::set_permissions(home.join("secrets"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        let file = home.join("secrets/ep.key");
        std::fs::write(&file, KEY).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let ctx = Ctx::with(home.clone(), home.clone(), Default::default(), 1_000.0);
    let strategy = pacer_config::strategy::load_strategy(&home).unwrap();
    (dir, ctx, strategy)
}

#[test]
fn the_key_is_a_secret_and_the_config_path_is_plain() {
    let (_dir, ctx, strategy) = home(true);
    let account = account_env(&ctx, &strategy, &json!({"account": "ep"})).unwrap();
    assert_eq!(
        account.secrets.get("PACER_KEY_EP").map(String::as_str),
        Some(KEY)
    );
    assert!(account.env.contains_key("OPENCODE_CONFIG"));
    assert!(account.env.values().all(|v| !v.contains(KEY)));
    assert!(account.env.keys().all(|k| !k.starts_with("PACER_KEY_")));
}

#[test]
fn an_absent_key_fails_the_launch_and_the_text_holds_no_key() {
    let (_dir, ctx, strategy) = home(false);
    let error = account_env(&ctx, &strategy, &json!({"account": "ep"}))
        .err()
        .unwrap();
    assert_eq!(error, "Key missing for endpoint ep");
}

#[test]
fn an_opencode_source_endpoint_account_takes_the_plain_env() {
    let (_dir, ctx, mut strategy) = home(false);
    strategy["accounts"]["oc"] =
        json!({"kind": "endpoint", "source": "opencode", "usage": "unmetered"});
    let account = account_env(&ctx, &strategy, &json!({"account": "oc"})).unwrap();
    assert!(account.env.is_empty());
    assert!(account.secrets.is_empty());
}

#[test]
fn with_the_endpoint_plugin_off_a_missing_key_is_still_reported_first() {
    let off = |with_key| {
        let (dir, ctx, strategy) = home(with_key);
        std::fs::write(
            ctx.pacer_home.join("strategy.yaml"),
            format!("{STRATEGY}plugins:\n  disabled: [pacer-endpoints]\n"),
        )
        .unwrap();
        let error = account_env(&ctx, &strategy, &json!({"account": "ep"}))
            .err()
            .unwrap();
        drop(dir);
        error
    };
    // `runnerEnv` reads the key, then asks the plugin.
    assert_eq!(off(false), "Key missing for endpoint ep");
    assert_eq!(off(true), pacer_plugin_ops::bundled::NO_ENDPOINTS);
}
