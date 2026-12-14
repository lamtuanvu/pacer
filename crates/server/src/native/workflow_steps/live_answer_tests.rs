#![allow(clippy::unwrap_used)]
use super::*;

#[test]
fn confirmed_delivery_is_adopted_after_marker_removal_without_posting_again() {
    let home = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        home.path().into(),
        home.path().join("pacer"),
        Default::default(),
        10.0,
    );
    let dir = home.path().join("attempt");
    std::fs::create_dir(&dir).unwrap();
    let request = "question.answer:q_fixture:1";
    // Crash seam: tracker confirmed delivery, structured question has not committed.
    let r = json!({"dir":dir,"pid":0,"driverRequest":"old","body":"yes","deliveryId":request});
    std::fs::write(
        dir.join("answer._old_.taken"),
        json!({"request":"old","text":"yes","deliveryId":request}).to_string(),
    )
    .unwrap();
    std::fs::write(
        dir.join("answer._old_.result"),
        json!({"ok":true,"request":"old","text":"yes","deliveryId":request}).to_string(),
    )
    .unwrap();
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    store.insert(&json!({"id":"t-20261214-000010-aabb","rev":1,"state":"running","createdAt":1,"attempts":[],"brief":{"goal":"fixture","repo":home.path()},"workflowQuestionDeliveries":{request:r}}),1.0).unwrap();
    // Tracker has removed the old marker and the task now asks something newer.
    store
        .update_current("t-20261214-000010-aabb", 2.0, |t| {
            t["question"] = json!({"text":"new question","at":2});
            Ok(())
        })
        .unwrap();
    answer(&ctx, &mut store, "t-20261214-000010-aabb", "yes", request).unwrap();
    answer(&ctx, &mut store, "t-20261214-000010-aabb", "yes", request).unwrap();
    assert!(!dir.join("answer._old_.json").exists());
    assert!(!dir.join("answer._new_.json").exists());
    assert_eq!(
        store.read("t-20261214-000010-aabb").unwrap().unwrap()["question"]["text"],
        "new question"
    );
    assert_eq!(
        answer(&ctx, &mut store, "t-20261214-000010-aabb", "no", request)
            .unwrap_err()
            .code,
        Code::Conflict
    );
}

#[test]
fn timeout_and_io_preserve_established_error_classes() {
    let dir = tempfile::tempdir().unwrap();
    // Taken with no result is an ambiguous timeout, never a second post.
    std::fs::write(
        dir.path().join("answer._old_.taken"),
        json!({"request":"old","text":"yes"}).to_string(),
    )
    .unwrap();
    let r = json!({"dir":dir.path(),"pid":0,"driverRequest":"old","body":"yes"});
    let e = deliver(&r, 1.0, Duration::ZERO).unwrap_err();
    assert_eq!(delivery_error(e).code, Code::Unavailable);
    assert!(!dir.path().join("answer._old_.json").exists());
    std::fs::create_dir(dir.path().join("answer._old_.result")).unwrap();
    let e = deliver(&r, 1.0, Duration::ZERO).unwrap_err();
    assert_eq!(delivery_error(e).code, Code::Internal);
}

#[test]
fn first_reservation_uses_the_request_at_question_creation_never_a_newer_one() {
    use pacer_exec::driver::{Dir, JournalLine};
    let dir = tempfile::tempdir().unwrap();
    let line = |seq, at, id| {
        serde_json::to_string(&JournalLine {
        seq, at, dir: Dir::Out,
        msg: json!({"type":"control_request","request_id":id,"request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"Which?"}]}}}),
    }).unwrap() + "\n"
    };
    std::fs::write(
        dir.path().join("protocol.jsonl"),
        line(1, 1000, "old") + &line(2, 3000, "new"),
    )
    .unwrap();
    let driver = pacer_agents::claude::ClaudeDriver::default();
    assert_eq!(request_at(dir.path(), &driver, 2.0), Some(json!("old")));
    assert_eq!(request_at(dir.path(), &driver, 4.0), Some(json!("new")));
    assert_eq!(request_at(dir.path(), &driver, 0.5), None);
}

#[test]
fn ordinary_publication_after_ownership_scan_cannot_supply_structured_success() {
    for received in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let r = json!({"dir":dir.path(),"pid":0,"driverRequest":"old","body":"structured","deliveryId":"question.answer:q:2"});
        let e = deliver_interleaved(&r, 1.0, Duration::ZERO, || {
            // Ordinary task.answer publishes after the structured ownership scan.
            // Model both its pending mailbox and the tracker's completed rename.
            let suffix = if received { "taken" } else { "json" };
            std::fs::write(
                dir.path().join(format!("answer._old_.{suffix}")),
                json!({"request":"old","text":"ordinary","at":1}).to_string(),
            )
            .unwrap();
            if received {
                std::fs::write(dir.path().join("answer._old_.result"), r#"{"ok":true}"#).unwrap();
            }
        })
        .unwrap_err();
        assert_eq!(delivery_error(e).code, Code::Conflict);
        let suffix = if received { "taken" } else { "json" };
        let winner: Value = serde_json::from_slice(
            &std::fs::read(dir.path().join(format!("answer._old_.{suffix}"))).unwrap(),
        )
        .unwrap();
        assert_eq!(winner["text"], "ordinary");
    }
}

#[test]
fn replacement_of_taken_cannot_rebind_an_ordinary_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let r = json!({"dir":dir.path(),"pid":0,"driverRequest":"old","body":"structured","deliveryId":"question.answer:q:2"});
    let pending = dir.path().join("answer._old_.json");
    let taken = dir.path().join("answer._old_.taken");
    let receipt = dir.path().join("answer._old_.result");
    let ordinary = json!({"request":"old","text":"ordinary","at":1});
    let structured = json!({"request":"old","text":"structured","deliveryId":r["deliveryId"]});
    let e = deliver_interleaved(&r, 1.0, Duration::ZERO, || {
        // Ordinary writer wins and is taken. Structured publication then reuses
        // the vacant name; the tracker takes it before replacing the old result.
        std::fs::write(&pending, ordinary.to_string()).unwrap();
        std::fs::rename(&pending, &taken).unwrap();
        std::fs::write(
            &receipt,
            json!({"ok":true,"request":"old","text":"ordinary","deliveryId":null}).to_string(),
        )
        .unwrap();
        std::fs::write(&pending, structured.to_string()).unwrap();
        std::fs::rename(&pending, &taken).unwrap();
    })
    .unwrap_err();
    assert_eq!(delivery_error(e).code, Code::Conflict);
    assert!(!pending.exists());
    // Every receipt identity field is required, even alongside our own taken payload.
    let matching =
        json!({"ok":true,"request":"old","text":"structured","deliveryId":r["deliveryId"]});
    for field in ["request", "text", "deliveryId"] {
        let mut wrong = matching.clone();
        wrong[field] = json!("other");
        std::fs::write(&receipt, wrong.to_string()).unwrap();
        assert_eq!(
            delivery_error(deliver(&r, 1.0, Duration::ZERO).unwrap_err()).code,
            Code::Conflict
        );
    }
    std::fs::write(&receipt, matching.to_string()).unwrap();
    deliver(&r, 1.0, Duration::ZERO).unwrap();
}
