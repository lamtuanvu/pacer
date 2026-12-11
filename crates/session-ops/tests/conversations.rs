#![allow(clippy::unwrap_used)]
use pacer_foundation::{Ctx, api::Code};
use pacer_session_ops::conversation;
use serde_json::json;

#[tokio::test]
async fn scoped_identities_are_refused_before_schema_or_effects() {
    for (key, value) in [
        ("PACER_ROLE", "executor"),
        ("PACER_WORK_GRANT", "pwg_test"),
        ("PACER_RUN_GRANT", "prg_test"),
        ("PACER_ASSISTANT_GRANT", "pag_test"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            tmp.path().join("home"),
            tmp.path().join("pacer"),
            [(key.into(), value.into())].into(),
            1800000000.0,
        );
        let error = conversation::create(&ctx, json!({})).await.unwrap_err();
        assert_eq!(error.code, Code::NotAllowed);
        assert!(!ctx.pacer_home.exists());
    }
}

#[tokio::test]
async fn fractions_and_oversized_attachment_lists_fail_natively() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        tmp.path().to_path_buf(),
        tmp.path().join("pacer"),
        Default::default(),
        1800000000.0,
    );
    assert_eq!(
        conversation::end(&ctx, json!({"id":"t","expect_rev":1.5}))
            .await
            .unwrap_err()
            .code,
        Code::InvalidInput
    );
    assert_eq!(
        conversation::create(&ctx, json!({"attachments":vec!["a";21]}))
            .await
            .unwrap_err()
            .code,
        Code::InvalidInput
    );
    assert!(!conversation::owns("session.agent.create"));
}
