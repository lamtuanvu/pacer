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

#[test]
fn a_chat_left_queued_by_a_dead_service_ends_and_one_being_opened_does_not() {
    use pacer_foundation::lock::{LockOptions, with_lock};
    let tmp = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        tmp.path().join("home"),
        tmp.path().join("pacer"),
        Default::default(),
        1800000000.0,
    );
    let chat = "t-20261211-211547-0001";
    let delegated = "t-20261211-211547-0002";
    let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).unwrap();
    for (id, interactive) in [(chat, false), (delegated, true)] {
        let mut record = json!({"id":id,"rev":1,"state":"queued","createdAt":ctx.now,"attempts":[],
            "requestedExecutor":"claude-code","interactionMode":"conversation",
            "conversation":{"activity":"starting","agentSessionId":"s-1"},
            "brief":{"goal":"probe","repo":tmp.path()}});
        if interactive {
            record["interactive"] = json!(true);
        }
        store.insert(&record, ctx.now).unwrap();
    }
    // `session.create` holds the first lock while it opens a chat, `session.resume` the second.
    for lock in ["session-create".to_owned(), format!("conversation-{chat}")] {
        with_lock(&ctx, &lock, LockOptions::default(), || {
            conversation::reconcile(&ctx).unwrap();
        })
        .unwrap();
        assert_eq!(store.read(chat).unwrap().unwrap()["state"], "queued");
    }
    conversation::reconcile(&ctx).unwrap();
    let ended = store.read(chat).unwrap().unwrap();
    assert_eq!(ended["state"], "failed");
    assert_eq!(ended["conversation"]["activity"], "ended");
    assert_eq!(ended["conversation"]["agentSessionId"], "s-1");
    assert_eq!(
        ended["result"]["report"],
        "pacer stopped before this session opened. Start it again."
    );
    // A delegated conversation waits for the drain, which starts it.
    assert_eq!(store.read(delegated).unwrap().unwrap()["state"], "queued");
}

#[test]
fn reconcile_requires_two_successful_dead_probes_even_without_a_pid() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("bin");
    let dir = tmp.path().join("run");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&dir).unwrap();
    let ps = bin.join("ps");
    let probe = |script: &str| {
        fs::write(&ps, script).unwrap();
        fs::set_permissions(&ps, fs::Permissions::from_mode(0o755)).unwrap();
    };
    let ctx = Ctx::with(
        tmp.path().join("home"),
        tmp.path().join("pacer"),
        [("PATH".into(), bin.display().to_string())].into(),
        1800000000.0,
    );
    let id = "t-20261211-211547-abcd";
    let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).unwrap();
    store
        .insert(
            &json!({"id":id,"rev":1,"state":"running","createdAt":ctx.now,"attempts":[],
        "interactionMode":"conversation","conversation":{"activity":"starting"},
        "brief":{"goal":"probe","repo":tmp.path()},"run":{"dir":dir,"attempt":1}}),
            ctx.now,
        )
        .unwrap();
    probe("#!/bin/sh\nexit 1\n");
    for _ in 0..3 {
        conversation::reconcile(&ctx).unwrap();
    }
    assert_eq!(store.read(id).unwrap().unwrap()["state"], "running");
    probe("#!/bin/sh\nexit 0\n");
    conversation::reconcile(&ctx).unwrap();
    assert_eq!(store.read(id).unwrap().unwrap()["state"], "running");
    // A failed probe resets the count, rather than contributing to death.
    probe("#!/bin/sh\nexit 1\n");
    conversation::reconcile(&ctx).unwrap();
    probe("#!/bin/sh\nexit 0\n");
    conversation::reconcile(&ctx).unwrap();
    assert_eq!(store.read(id).unwrap().unwrap()["state"], "running");
    conversation::reconcile(&ctx).unwrap();
    assert_eq!(store.read(id).unwrap().unwrap()["state"], "failed");
}

#[tokio::test]
async fn failed_probe_refuses_resume_with_retryable_conflict() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("bin");
    let dir = tmp.path().join("run");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&dir).unwrap();
    fs::write(bin.join("ps"), "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(bin.join("ps"), fs::Permissions::from_mode(0o755)).unwrap();
    let ctx = Ctx::with(
        tmp.path().join("home"),
        tmp.path().join("pacer"),
        [("PATH".into(), bin.display().to_string())].into(),
        1800000000.0,
    );
    let id = "t-20261211-211548-abcd";
    let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).unwrap();
    store
        .insert(
            &json!({"id":id,"rev":1,"state":"stopped","createdAt":ctx.now,"attempts":[],
        "interactionMode":"conversation","conversation":{"activity":"ended"},
        "brief":{"goal":"probe","repo":tmp.path()},"run":{"dir":dir,"attempt":1}}),
            ctx.now,
        )
        .unwrap();
    let current = store.read(id).unwrap().unwrap();
    let error = conversation::resume(&ctx, json!({"id":id,"expect_rev":current["rev"]}))
        .await
        .unwrap_err();
    assert_eq!(error.code, Code::Conflict);
    assert!(error.message.contains("retry"));
    assert_eq!(store.read(id).unwrap().unwrap()["state"], "stopped");
}
