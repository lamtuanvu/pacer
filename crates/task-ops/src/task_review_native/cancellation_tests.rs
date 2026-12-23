#![allow(clippy::unwrap_used)]
use super::*;

const ID: &str = "t-20261213-000007-abcd";
fn fixture() -> (tempfile::TempDir, Ctx, TaskStore) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().join("home"),
        dir.path().join("pacer"),
        Default::default(),
        100.0,
    );
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    store.insert(&json!({"id": ID,"rev":1,"state":"done","createdAt":10,"brief":{"repo":"fixture","goal":"review","feedback":"earlier"},"kind":"tests","harnessSession":"fixture-session","result":{"executor":"fixture","text":"done","worktree":"fixture-tree"},"attempts":[],"fallbackPending":true}),10.0).unwrap();
    (dir, ctx, store)
}

#[test]
fn cancellable_verdict_and_resume_preserve_lifecycle_records() {
    let (_a, ctx, mut a) = fixture();
    let (_b, _, mut b) = fixture();
    let request =
        parse(&json!({"id":ID,"verdict":"accept","expect_rev":1,"note":"reviewed","kind":"docs"}))
            .unwrap();
    let expected = record(&ctx, &mut a, &request, None, 1.0).unwrap();
    let actual =
        record_cancellable(&ctx, &mut b, &request, None, 1.0, &Cancellation::default()).unwrap();
    assert_eq!(actual, expected);
    let expected =
        pacer_lifecycle::resume_turn(&mut a, ID, 2, &Turn::Feedback("more work".into()), 200.0)
            .unwrap();
    let actual =
        resume_feedback_cancellable(&mut b, ID, 2, "more work", 200.0, &Cancellation::default())
            .unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn cancelled_verdict_and_resume_leave_records_untouched() {
    let (_dir, ctx, mut store) = fixture();
    let before = store.read(ID).unwrap().unwrap();
    let cancel = Cancellation::default();
    drop(CancelOnDrop::new(cancel.clone()));
    let request = parse(&json!({"id":ID,"verdict":"reject","expect_rev":1})).unwrap();
    assert!(record_cancellable(&ctx, &mut store, &request, None, 1.0, &cancel).is_err());
    assert_eq!(store.read(ID).unwrap().unwrap(), before);
    assert!(resume_feedback_cancellable(&mut store, ID, 1, "more work", 200.0, &cancel).is_err());
    assert_eq!(store.read(ID).unwrap().unwrap(), before);
}
