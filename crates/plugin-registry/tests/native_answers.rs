#![allow(clippy::unwrap_used)]

use pacer_foundation::Ctx;
use pacer_machine_ops::machine_identity::{Env, machine_get};
use pacer_plugin_registry::{CallAnswers, PluginRegistry, RegistryEnv};
use pacer_plugin_runtime::HostAnswers;
use serde_json::json;
use std::{
    collections::HashSet,
    fs,
    sync::Arc,
    time::{Duration, Instant},
};

#[tokio::test]
async fn call_answers_signs_with_audit_for_declared_purpose() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().to_path_buf(),
        dir.path().to_path_buf(),
        Default::default(),
        1.0,
    );
    let env = Env::system();
    machine_get(&ctx, &env).unwrap();
    let reg = Arc::new(PluginRegistry::new(vec![], RegistryEnv::from_ctx(&ctx)));
    let manifest = json!({
        "id":"demo","version":"1.0.0","publisher":"t","host":">=1.4.0",
        "capabilities":[{"name":"identity.sign","scopes":["conformance"]}]
    });
    let mut sealed = HashSet::new();
    sealed.insert("capability.identity.sign".into());
    let answers = CallAnswers::new(ctx.clone(), "demo", manifest, reg, sealed);
    let params = json!({"purpose":"conformance","payload":"Y29uZm9ybWFuY2U="});
    let signed = HostAnswers::answer(
        answers.as_ref(),
        "capability.identity.sign",
        params,
        Instant::now() + Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert!(signed.get("signature").and_then(|v| v.as_str()).is_some());
    let audit = fs::read_to_string(ctx.pacer_home.join("logs/identity-audit.jsonl")).unwrap();
    let line: serde_json::Value = serde_json::from_str(audit.lines().last().unwrap()).unwrap();
    assert_eq!(line["outcome"], "signed");
}
